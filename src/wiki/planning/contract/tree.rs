//! 模型只提交嵌套建议。所有永久身份由预览层分配，子树补全不能更改父层。
use super::*;

const MAX_SUBTREES: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    strategy: Option<String>,
    reason: Option<String>,
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    title: String,
    children: Option<Vec<Item>>,
    summary: Option<String>,
    template: Option<String>,
    files: Option<Vec<String>>,
    reuse: Option<String>,
    page_title: Option<String>,
    expand: Option<Vec<String>>,
}

pub(in crate::wiki::planning) struct Node {
    pub title: String,
    pub page: Option<Page>,
    pub children: Vec<Node>,
    pub expand: Vec<String>,
}

pub(in crate::wiki::planning) enum Page {
    New(PageSpec),
    Reuse(String),
}

#[derive(Default)]
pub(in crate::wiki::planning) struct Plan {
    pub strategy: String,
    pub reason: String,
    pub nodes: Vec<Node>,
    pub changes: BTreeMap<String, PageSpec>,
    pub reused: BTreeSet<String>,
    pub skipped: usize,
    pub lifted: usize,
    count: usize,
}

type Checked<T> = std::result::Result<T, ParseFailure>;

fn invalid(message: UiMessage, kind: &'static str) -> ParseFailure {
    ParseFailure::new(message, kind, "请根据示例重新提交完整目录", "Return a complete catalog matching the example")
}

fn decode(raw: &str, split: bool) -> Checked<Response> {
    let text = extract_json_slice(raw)?;
    let malformed = || invalid(msg::SCHEMA, "schema");
    // serde 也可将定长数组解为结构体。先检查形状与深度，再从原文反序列化以拒绝重复键。
    let value: Value = serde_json::from_str(text).map_err(|_| malformed())?;
    // 自动建议只接受理由和直接子页，在通用协议补默认值或压平分组之前拒绝额外字段。
    if split && (!value["reason"].is_string() || value.as_object().is_none_or(|v| v.len() != 2)) {
        return Err(malformed());
    }
    let mut rows = vec![(&value["items"], 1)];
    let mut count = 0;
    while let Some((items, depth)) = rows.pop() {
        let items = items.as_array().ok_or_else(malformed)?;
        count += items.len();
        if count > MAX_NODES || depth > MAX_DEPTH * 2 { return Err(invalid(msg::NODE, "size")); }
        for item in items {
            let object = item.as_object().ok_or_else(malformed)?;
            if split && (object.len() != 3 || !item["title"].is_string() || !item["files"].is_array()
                || item["summary"].as_str().is_none_or(|s| s.trim().is_empty()))
            { return Err(malformed()); }
            if !item["children"].is_null() { rows.push((&item["children"], depth + 1)); }
        }
    }
    serde_json::from_str(text).map_err(|_| malformed())
}

fn checked_text(raw: &str, limit: usize) -> Checked<String> {
    let text = raw.trim().replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
    if !valid_text(&text, limit) { return Err(invalid(msg::INVALID_TEXT, "invalid_text")); }
    Ok(text)
}

struct Normalizer<'a> {
    evidence: &'a Evidence,
    policy: &'a WikiAccessPolicy,
    config: &'a PlanConfig,
    plan: Plan,
    subtree: bool,
}

impl Normalizer<'_> {
    fn paths(&mut self, raw: Vec<String>, roots: &[String]) -> Checked<Vec<String>> {
        let mut paths = BTreeSet::new();
        for raw in raw {
            let path = raw.trim();
            let path = path.strip_prefix("./").unwrap_or(path);
            if path.is_empty() { self.plan.skipped += 1; continue; }
            if !evidence::safe_path(path) || !self.policy.allows(path) || !catalog::includes(roots, path) {
                return Err(invalid(msg::SCOPE, "out_of_scope"));
            }
            if self.evidence.files.contains_key(path) { paths.insert(path.to_owned()); }
            else { self.plan.skipped += 1; }
        }
        if paths.is_empty() { return Err(invalid(msg::EVIDENCE, "missing_evidence")); }
        Ok(paths.into_iter().collect())
    }

    fn page(&mut self, item: &mut Item, title: &str) -> Checked<Option<Page>> {
        let reuse = item.reuse.as_deref().map(str::trim).filter(|id| !id.is_empty());
        if reuse.is_none() && item.files.as_ref().is_none_or(Vec::is_empty) {
            if item.children.is_none() && (item.template.is_some() || item.summary.is_some()) {
                return Err(invalid(msg::EVIDENCE, "missing_evidence"));
            }
            return Ok(None);
        }
        let old = reuse.map(|id| self.evidence.references.get(id).ok_or_else(|| invalid(msg::REUSE, "unknown_reuse"))).transpose()?;
        let mut spec = old.map(|old| old.spec.clone()).unwrap_or_else(|| PageSpec {
            title: title.into(), summary: title.into(), template: "feature".into(),
            roots: self.policy.roots().unwrap_or_default().to_vec(), ..Default::default()
        });
        // 重命名导航节点不应改变旧页的生成要求。
        if let Some(value) = item.page_title.as_ref() { spec.title = checked_text(value, 200)?; }
        if let Some(value) = item.summary.as_ref().filter(|v| !v.trim().is_empty()) {
            spec.summary = checked_text(value, 1600)?;
        }
        if let Some(template) = item.template.as_ref().filter(|v| !v.trim().is_empty()) {
            spec.template = template.trim().to_ascii_lowercase();
            if spec.template == "overview" || template_focus(&spec.template, Language::En).is_none() {
                return Err(invalid(msg::DOCUMENT, "template"));
            }
        }
        if let Some(paths) = item.files.take().filter(|paths| !paths.is_empty()) {
            spec.evidence = self.paths(paths, &spec.roots)?;
            if old.is_some_and(|old| !spec.evidence.iter().any(|p| old.files.contains(p))) {
                return Err(invalid(msg::SPEC, "anchor"));
            }
        }
        if spec.template == "file" && spec.evidence.len() != 1 { return Err(invalid(msg::DOCUMENT, "file_count")); }
        if let Some(old) = old {
            if !self.plan.reused.insert(old.slug.clone()) { return Err(invalid(msg::REUSE, "duplicate_reuse")); }
            if spec != old.spec { self.plan.changes.insert(old.slug.clone(), spec); }
            Ok(Some(Page::Reuse(old.slug.clone())))
        } else {
            Ok(Some(Page::New(spec)))
        }
    }

    fn items(&mut self, items: Vec<Item>, depth: usize) -> Checked<Vec<Node>> {
        let mut result = Vec::new();
        for mut item in items {
            let title = checked_text(&item.title, 200)?;
            let page = self.page(&mut item, &title)?;
            let children = self.items(item.children.unwrap_or_default(), depth + 1)?;
            let expand = if let Some(files) = item.expand.filter(|paths| !paths.is_empty()) {
                if self.subtree || depth != 1 || self.config.depth < 2 || !children.is_empty() || page.is_some() {
                    return Err(invalid(msg::NODE, "invalid_expansion"));
                }
                self.paths(files, &[])?
            } else { Vec::new() };
            // 超深页按原次序提到最近的合法层。被压平的纯分组不保留空壳。
            let flatten = depth >= self.config.depth;
            if depth > self.config.depth && page.is_some() { self.plan.lifted += 1; }
            if page.is_some() || !expand.is_empty() || (!children.is_empty() && !flatten) {
                self.plan.count += 1;
                let mut node = Node { title, page, children: Vec::new(), expand };
                if !flatten { node.children = children; result.push(node); continue; }
                result.push(node);
            }
            result.extend(children);
        }
        Ok(result)
    }
}

pub(in crate::wiki::planning) fn parse(
    raw: &str, evidence: &Evidence, config: &PlanConfig, policy: &WikiAccessPolicy, subtree: bool,
) -> Checked<Plan> {
    normalize(decode(raw, false)?, evidence, config, policy, subtree)
}

pub(in crate::wiki::planning) fn parse_split(
    raw: &str, evidence: &Evidence, config: &PlanConfig, policy: &WikiAccessPolicy,
) -> Checked<Plan> {
    let plan = normalize(decode(raw, true)?, evidence, config, policy, false)?;
    if plan.skipped != 0 { return Err(invalid(msg::EVIDENCE, "missing_evidence")); }
    Ok(plan)
}

fn normalize(
    response: Response, evidence: &Evidence, config: &PlanConfig, policy: &WikiAccessPolicy, subtree: bool,
) -> Checked<Plan> {
    let strategy = response.strategy.unwrap_or_default().trim().to_ascii_lowercase();
    let strategy = if config.strategy != "auto" {
        if !strategy.is_empty() && strategy != config.strategy { return Err(invalid(msg::STRATEGY, "strategy")); }
        config.strategy.clone()
    } else if matches!(strategy.as_str(), "" | "auto") { "architecture".into() }
    else if STRATEGIES.contains(&strategy.as_str()) && strategy != "custom" { strategy }
    else { return Err(invalid(msg::STRATEGY, "strategy")); };
    let reason = response.reason.map(|s| checked_text(&s, 1000)).transpose()?.unwrap_or_default();
    let mut normalize = Normalizer { evidence, config, policy, subtree, plan: Plan { reason, strategy, ..Default::default() } };
    normalize.plan.nodes = normalize.items(response.items, if subtree { 2 } else { 1 })?;
    if normalize.plan.nodes.is_empty() { return Err(invalid(msg::EVIDENCE, "empty_plan")); }
    if normalize.plan.nodes.iter().filter(|n| !n.expand.is_empty()).count() > MAX_SUBTREES {
        return Err(invalid(msg::NODE, "expansion_limit"));
    }
    Ok(normalize.plan)
}

impl Plan {
    pub fn attach(&mut self, index: usize, subtree: Plan) -> Checked<()> {
        if self.count + subtree.count > MAX_NODES { return Err(invalid(msg::NODE, "size")); }
        if !self.reused.is_disjoint(&subtree.reused) { return Err(invalid(msg::REUSE, "duplicate_reuse")); }
        self.nodes[index].children = subtree.nodes;
        self.nodes[index].expand.clear();
        self.reused.extend(subtree.reused);
        self.changes.extend(subtree.changes);
        self.skipped += subtree.skipped;
        self.lifted += subtree.lifted;
        self.count += subtree.count;
        Ok(())
    }
}
