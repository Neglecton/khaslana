//! 拒绝仅绑定到本仓库永久页面和这次建议实际涉及的来源。目录移动、正文重写及无关提交不影响决定。
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use khaslana::wiki::access::WikiAccessPolicy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(test)]
#[path = "../../tests/wiki_generation_flow/decision.rs"]
mod tests;

#[derive(Serialize, Deserialize)]
struct Decision {
    files: BTreeSet<String>,
    fingerprint: String,
}

fn key(repo: &str, catalog: &WikiCatalog, slug: &str) -> khaslana::Result<String> {
    let page = catalog.page_ids.get(slug).ok_or_else(workspace_changed)?;
    let id = Sha256::digest(format!("{repo}\0{page}"));
    Ok(format!("wiki_split_rejected_v1:{}", URL_SAFE_NO_PAD.encode(id)))
}

fn fingerprint(spec: &PageSpec, files: &BTreeSet<String>, tree: &git2::Tree<'_>) -> khaslana::Result<String> {
    let sorted = |items: &[String]| items.iter().cloned().collect::<BTreeSet<_>>();
    let inputs = (&spec.template, &spec.summary, sorted(&spec.roots), sorted(&spec.evidence), files);
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(&inputs).map_err(|_| workspace_changed())?);
    for path in files {
        match tree.get_path(Path::new(path)) {
            Ok(entry) if matches!(entry.filemode(), 0o100644 | 0o100755) => digest.update(entry.id().as_bytes()),
            Ok(_) => digest.update([0]),
            Err(e) if e.code() == git2::ErrorCode::NotFound => digest.update([0]),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(URL_SAFE_NO_PAD.encode(digest.finalize()))
}

pub(super) fn lookup(storage: &khaslana::AppStorage, repo: &str, catalog: &WikiCatalog, slug: &str,
    spec: &PageSpec, policy: &WikiAccessPolicy, tree: &git2::Tree<'_>) -> khaslana::Result<Option<bool>> {
    let Some(value) = storage.get_meta_value(&key(repo, catalog, slug)?)? else { return Ok(None) };
    let Ok(saved) = serde_json::from_str::<Decision>(&value) else { return Ok(None) };
    if !saved.files.iter().all(|path| policy.allows(path)) { return Ok(Some(false)); }
    Ok(Some(saved.fingerprint == fingerprint(spec, &saved.files, tree)?))
}

pub(super) fn remember(storage: &khaslana::AppStorage, repo: &str, catalog: &WikiCatalog,
    spec: &PageSpec, proposal: &SplitProposal, tree: &git2::Tree<'_>) -> khaslana::Result<()> {
    let files = spec.evidence.iter().chain(proposal.children().iter().flat_map(|child| &child.evidence)).cloned().collect();
    let record = Decision { fingerprint: fingerprint(spec, &files, tree)?, files };
    let value = serde_json::to_string(&record).map_err(|_| workspace_changed())?;
    storage.set_meta_value(&key(repo, catalog, proposal.slug())?, &value)
}
