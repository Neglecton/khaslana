use std::collections::BTreeMap;

use crate::types::{ChangeState, CommitFileChange, CommitInfo, CommitRefInfo, HistoryScope};

use super::refs::Refs;
use super::{
    Git, RemoteExecutor, Result, check_path, domain, error, line, malformed, oid, records, text,
};

pub fn history(
    exec: &dyn RemoteExecutor,
    root: &str,
    scope: HistoryScope,
    filter: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<Vec<CommitInfo>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    if let Some(path) = filter {
        check_path(path)?;
    }
    let git = Git::new(exec, root)?;
    let head = git.optional(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        "HEAD^{commit}",
    ])?;
    let head = head
        .as_deref()
        .map(line)
        .transpose()?
        .map(oid)
        .transpose()?;
    if head.is_none() && scope == HistoryScope::CurrentBranch {
        return Ok(Vec::new());
    }
    let refs = Refs::read(&git)?.decorations(head);
    let offset = format!("--skip={offset}");
    let limit = format!("--max-count={limit}");
    // 使用 -z 和固定字段数，不从日期、提交正文或可能含逗号的装饰文字切分记录。
    let mut args = vec![
        "--literal-pathspecs",
        "log",
        "--topo-order",
        "--no-show-signature",
        "--no-notes",
        "--no-decorate",
        "--no-color",
        "--no-patch",
        "--no-follow",
        "--encoding=UTF-8",
        "-z",
        "--format=%H%x00%P%x00%ct%x00%an%x00%ae%x00%cn%x00%ce%x00%s%x00%B",
        &offset,
        &limit,
    ];
    if scope == HistoryScope::AllRefs {
        args.extend(["--branches", "--remotes", "--tags"]);
    }
    if let Some(id) = head {
        args.push(id);
    }
    args.push("--");
    if let Some(path) = filter {
        args.push(path);
    }
    parse_log(&git.run(&args)?, refs)
}

pub(super) fn parse_log(
    data: &[u8],
    mut refs: BTreeMap<String, Vec<CommitRefInfo>>,
) -> Result<Vec<CommitInfo>> {
    let mut commits = Vec::new();
    let mut iter = records(data)?;
    while let Some(id) = iter.next() {
        let id = oid(text(id)?)?;
        let mut next = || iter.next().ok_or_else(malformed);
        let parents = text(next()?)?
            .split_ascii_whitespace()
            .map(|s| oid(s).map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        let time = text(next()?)?.parse().map_err(|_| malformed())?;
        let mut field = || next().map(|b| String::from_utf8_lossy(b).into_owned());
        let author = field()?;
        let author_email = field()?;
        let committer = field()?;
        let committer_email = field()?;
        commits.push(CommitInfo {
            oid: id.to_owned(),
            short_oid: id[..8].to_owned(),
            parents,
            time,
            author,
            author_email: (!author_email.is_empty()).then_some(author_email),
            committer,
            committer_email: (!committer_email.is_empty()).then_some(committer_email),
            summary: field()?,
            message: field()?,
            refs: refs.remove(id).unwrap_or_default(),
        });
    }
    Ok(commits)
}

#[derive(Debug)]
pub(super) struct Delta {
    pub file: CommitFileChange,
    pub old_blob: Option<String>,
    pub new_blob: Option<String>,
}

fn object(mode: &str, id: &str) -> Result<Option<String>> {
    if !matches!(mode, "100644" | "100755" | "120000" | "160000" | "000000") {
        return Err(malformed());
    }
    if mode == "000000" {
        return Ok(None);
    }
    oid(id)?;
    Ok((mode != "160000").then(|| id.to_owned()))
}

pub(super) fn parse_deltas(data: &[u8]) -> Result<Vec<Delta>> {
    let mut files = Vec::new();
    let mut iter = records(data)?;
    while let Some(row) = iter.next() {
        let header = text(row)?.strip_prefix(':').ok_or_else(malformed)?;
        let columns: Vec<_> = header.split(' ').collect();
        let [old_mode, new_mode, old, new, code] = columns.as_slice() else {
            return Err(malformed());
        };
        let status = match code.as_bytes().first() {
            Some(b'A' | b'C') => ChangeState::Added,
            Some(b'D') => ChangeState::Deleted,
            Some(b'M') => ChangeState::Modified,
            Some(b'R') => ChangeState::Renamed,
            Some(b'T') => ChangeState::Typechange,
            _ => return Err(malformed()),
        };
        let mut next_path = || -> Result<String> {
            let path = text(iter.next().ok_or_else(malformed)?)?;
            check_path(path)?;
            Ok(path.to_owned())
        };
        // raw -z 与 porcelain v2 的双路径记录顺序相反，这里先旧后新。
        let first = next_path()?;
        let (path, old_path) = if code.starts_with(['R', 'C']) {
            (next_path()?, Some(first))
        } else {
            (first, None)
        };
        files.push(Delta {
            file: CommitFileChange {
                path,
                old_path,
                status,
            },
            old_blob: object(old_mode, old)?,
            new_blob: object(new_mode, new)?,
        });
    }
    files.sort_by(|a, b| a.file.path.cmp(&b.file.path));
    Ok(files)
}

pub(super) const SHOW: &[&str] = &[
    "show",
    "--format=",
    "--no-notes",
    "--no-show-signature",
    "--diff-merges=first-parent",
    "--root",
];

pub(super) fn deltas(git: &Git<'_>, id: &str) -> Result<Vec<Delta>> {
    // 仅接收本仓库格式的完整提交 OID，不能把 SHA-256 仓库中的 40 位前缀或标签当作提交。
    oid(id)?;
    let check = git.run(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{id}^{{commit}}"),
    ])?;
    if !line(&check)?.eq_ignore_ascii_case(id) {
        return Err(error(domain::INVALID_OID));
    }
    let mut args = SHOW.to_vec();
    args.extend([
        "--raw",
        "--no-abbrev",
        "-z",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--find-renames",
        "--ignore-submodules=none",
        id,
        "--",
    ]);
    parse_deltas(&git.run(&args)?)
}

pub fn commit_files(
    exec: &dyn RemoteExecutor,
    root: &str,
    oid: &str,
) -> Result<Vec<CommitFileChange>> {
    Ok(deltas(&Git::new(exec, root)?, oid)?
        .into_iter()
        .map(|delta| delta.file)
        .collect())
}
