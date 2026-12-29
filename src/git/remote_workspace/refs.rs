use std::collections::BTreeMap;

use crate::credentials::display_remote_url as display_url;
use crate::types::{
    BranchInfo, BranchKind, BranchSyncStatus, CommitRefInfo, CommitRefKind, RemoteInfo, StashInfo,
    TagInfo,
};
use sha2::{Digest, Sha256};

use super::super::{BRANCH_SYNC_UNPUSHED_OID_LIMIT, ref_kind_order};
use super::{Git, RemoteExecutor, Result, check_remote, line, malformed, oid, records, text};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ref {
    pub oid: String,
    pub symbolic: Option<String>,
    pub upstream: Option<String>,
    counts: Option<(usize, usize)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refs(pub BTreeMap<String, Ref>);

// track 的说明文字受 Git 语言包影响，只按 trackshort 的机器标志和数字取值。
fn tracking_counts(short: &str, track: &str) -> Option<(usize, usize)> {
    let mut numbers = track
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty());
    match short {
        "=" => Some((0, 0)),
        ">" => Some((numbers.next()?.parse().ok()?, 0)),
        "<" => Some((0, numbers.next()?.parse().ok()?)),
        "<>" => Some((numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?)),
        _ => None,
    }
}

fn short_name(name: &str) -> &str {
    name.strip_prefix("refs/remotes/")
        .or_else(|| name.strip_prefix("refs/heads/"))
        .unwrap_or(name)
}

impl Refs {
    pub fn read(git: &Git<'_>) -> Result<Self> {
        let output = git.run(&[
            "for-each-ref", "--sort=refname",
            "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(symref)%00%(upstream)%00%(upstream:trackshort)%00%(upstream:track,nobracket)",
            "refs/heads", "refs/remotes", "refs/tags",
        ])?;
        let mut refs = BTreeMap::new();
        for row in text(&output)?.split_terminator('\n') {
            let fields: Vec<_> = row.split('\0').collect();
            let [name, id, peeled, symref, upstream, short, track] = fields.as_slice() else {
                return Err(malformed());
            };
            let target = if name.starts_with("refs/tags/") && !peeled.is_empty() {
                *peeled
            } else {
                *id
            };
            let entry = Ref {
                oid: oid(target)?.to_owned(),
                symbolic: (!symref.is_empty()).then(|| (*symref).to_owned()),
                upstream: (!upstream.is_empty()).then(|| (*upstream).to_owned()),
                counts: tracking_counts(short, track),
            };
            if refs.insert((*name).to_owned(), entry).is_some() {
                return Err(malformed());
            }
        }
        Ok(Self(refs))
    }

    pub fn local(&self, name: &str) -> Option<&Ref> {
        self.0
            .get(&format!("refs/heads/{name}"))
            .filter(|r| r.symbolic.is_none())
    }

    pub fn branches(&self, head: Option<&str>) -> Vec<BranchInfo> {
        self.0
            .iter()
            .filter_map(|(name, entry)| {
                let local = name.starts_with("refs/heads/");
                if entry.symbolic.is_some() || (!local && !name.starts_with("refs/remotes/")) {
                    return None;
                }
                let name = short_name(name);
                Some(BranchInfo {
                    name: name.to_owned(),
                    kind: if local {
                        BranchKind::Local
                    } else {
                        BranchKind::Remote
                    },
                    is_head: local && head == Some(name),
                    upstream: entry.upstream.as_deref().map(|s| short_name(s).to_owned()),
                    ahead: entry.counts.map(|c| c.0),
                    behind: entry.counts.map(|c| c.1),
                })
            })
            .collect()
    }

    pub fn tags(&self) -> Vec<TagInfo> {
        self.0
            .keys()
            .filter_map(|name| {
                name.strip_prefix("refs/tags/").map(|name| TagInfo {
                    name: name.to_owned(),
                })
            })
            .collect()
    }

    pub fn decorations(&self, head: Option<&str>) -> BTreeMap<String, Vec<CommitRefInfo>> {
        let mut by_oid = BTreeMap::<String, Vec<_>>::new();
        if let Some(id) = head {
            by_oid
                .entry(id.to_owned())
                .or_default()
                .push(CommitRefInfo {
                    name: "HEAD".into(),
                    kind: CommitRefKind::Head,
                });
        }
        for (name, entry) in &self.0 {
            if entry.symbolic.is_some() {
                continue;
            }
            let (name, kind) = if let Some(branch) = name.strip_prefix("refs/heads/") {
                (branch, CommitRefKind::LocalBranch)
            } else if let Some(branch) = name.strip_prefix("refs/remotes/") {
                (branch, CommitRefKind::RemoteBranch)
            } else if let Some(tag) = name.strip_prefix("refs/tags/") {
                (tag, CommitRefKind::Tag)
            } else {
                continue;
            };
            by_oid
                .entry(entry.oid.clone())
                .or_default()
                .push(CommitRefInfo {
                    name: name.into(),
                    kind,
                });
        }
        for list in by_oid.values_mut() {
            list.sort_by_key(|r| ref_kind_order(&r.kind));
        }
        by_oid
    }

    pub fn sync(
        &self,
        git: &Git<'_>,
        head: Option<&str>,
        remote: Option<&str>,
    ) -> Result<Option<BranchSyncStatus>> {
        let Some(branch) = head else { return Ok(None) };
        let Some(local) = self.local(branch) else {
            return Ok(None);
        };
        let prefix = format!("refs/remotes/{}/", remote.unwrap_or("origin"));
        let upstream = local.upstream.as_deref().filter(|name| {
            (remote.is_none() || name.starts_with(&prefix)) && self.0.contains_key(*name)
        });
        let fallback = format!("{prefix}{branch}");
        let target = upstream.unwrap_or(&fallback);
        let Some(other) = self.0.get(target) else {
            return Ok(None);
        };
        let (ahead, behind) = if local.oid == other.oid {
            (0, 0)
        } else if let Some(counts) = upstream.and(local.counts) {
            counts
        } else {
            let range = format!("{}...{}", local.oid, other.oid);
            let out = git.run(&["rev-list", "--left-right", "--count", &range, "--"])?;
            let (a, b) = line(&out)?.split_once('\t').ok_or_else(malformed)?;
            (
                a.parse().map_err(|_| malformed())?,
                b.parse().map_err(|_| malformed())?,
            )
        };
        let mut unpushed_oids = Vec::new();
        if ahead != 0 {
            let range = format!("{}..{}", other.oid, local.oid);
            let max = format!("--max-count={BRANCH_SYNC_UNPUSHED_OID_LIMIT}");
            let out = git.run(&["rev-list", "--topo-order", &max, &range, "--"])?;
            for row in text(&out)?.lines() {
                unpushed_oids.push(oid(row)?.to_owned());
            }
            if unpushed_oids.len() != ahead.min(BRANCH_SYNC_UNPUSHED_OID_LIMIT) {
                return Err(malformed());
            }
        }
        Ok(Some(BranchSyncStatus {
            branch: branch.to_owned(),
            upstream: Some(short_name(target).to_owned()),
            ahead,
            behind,
            unpushed_oids,
            unpushed_oids_truncated: ahead > BRANCH_SYNC_UNPUSHED_OID_LIMIT,
        }))
    }
}

pub fn sync_for_remote(
    exec: &dyn RemoteExecutor,
    root: &str,
    remote: &str,
) -> Result<Option<BranchSyncStatus>> {
    check_remote(remote)?;
    let git = Git::new(exec, root)?;
    let Some(raw) = git.optional(&["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])? else {
        return Ok(None);
    };
    let branch = line(&raw)?
        .strip_prefix("refs/heads/")
        .ok_or_else(malformed)?;
    Refs::read(&git)?.sync(&git, Some(branch), Some(remote))
}

// 版本校验包含真实 URL 和重写规则，但它们只进入摘要。显示层不接收 URL 凭据。
pub(super) struct RemoteConfig {
    pub remotes: Vec<RemoteInfo>,
    pub push_urls: BTreeMap<String, String>,
    pub digest: [u8; 32],
}

pub(super) fn remotes(git: &Git<'_>) -> Result<RemoteConfig> {
    let data = git
        .optional(&[
            "config",
            "--null",
            "--get-regexp",
            r"^(remote\..*\.(url|pushurl|mirror|fetch)|url\..*\.(insteadof|pushinsteadof))$",
        ])?
        .unwrap_or_default();
    let mut fetch = BTreeMap::<&str, Vec<String>>::new();
    let mut push = BTreeMap::<&str, Vec<String>>::new();
    let mut rewrite = false;
    for record in records(&data)? {
        let Some((key, url)) = text(record)?.split_once('\n') else { continue };
        if key.starts_with("url.") {
            rewrite = true;
            continue;
        }
        let Some((name, field)) = key.strip_prefix("remote.").and_then(|s| s.rsplit_once('.')) else {
            continue;
        };
        let urls = match field {
            "url" => &mut fetch,
            "pushurl" => &mut push,
            _ => continue,
        };
        if url.contains(['\n', '\r']) { return Err(malformed()); }
        if !url.is_empty() {
            urls.entry(name).or_default().push(display_url(url));
        }
    }
    let mut remotes = Vec::new();
    let mut push_urls = BTreeMap::new();
    for (name, urls) in fetch {
        // 普通配置直接取首个拉取地址及全部推送地址。有 URL 重写时请设备端 Git
        // 解析最长匹配及 pushInsteadOf 的优先级，原始地址只参与摘要。
        let (url, destinations) = if rewrite && check_remote(name).is_ok() {
            let url = git.run(&["remote", "get-url", "--", name])?;
            let targets = git.run(&["remote", "get-url", "--push", "--all", "--", name])?;
            (display_url(line(&url)?), text(&targets)?.lines().map(display_url).collect())
        } else {
            (urls[0].clone(), push.remove(name).unwrap_or(urls))
        };
        push_urls.insert(name.to_owned(), destinations.join("\n"));
        remotes.push(RemoteInfo { name: name.to_owned(), url, credential_record_id: None });
    }
    Ok(RemoteConfig { remotes, push_urls, digest: Sha256::digest(&data).into() })
}

pub(super) fn stashes(git: &Git<'_>) -> Result<Vec<StashInfo>> {
    let output = git.run(&[
        "stash",
        "list",
        "--no-show-signature",
        "-z",
        "--format=%H%x00%gs",
    ])?;
    let mut records = records(&output)?;
    let mut stashes = Vec::new();
    while let Some(id) = records.next() {
        let message = records.next().ok_or_else(malformed)?;
        stashes.push(StashInfo {
            index: stashes.len(),
            oid: oid(text(id)?)?.to_owned(),
            message: String::from_utf8_lossy(message).into_owned(),
        });
    }
    Ok(stashes)
}
