use crate::types::{
    ChangeState, DiffEncodingChoice, DiffEncodingInfo, DiffLine, DiffLineKind, DiffScope, FileDiff,
};

use super::super::{
    DIFF_ENCODING_SAMPLE_LIMIT, FULL_FILE_MAX_BYTES, decode_diff_line, diff_context_lines,
    expand_tabs_for_display, path_has_binary_extension, resolve_diff_encoding,
};
use super::history::{SHOW, deltas};
use super::status::Status;
use super::{
    Git, RemoteExecutor, Result, check_path, checked, domain, error, malformed, messages, records,
    text,
};

// 即使是紧凑视图也不能无限制分配逐行字符串。传输层另有独立的命令输出上限。
const MAX_PATCH: usize = 16 * 1024 * 1024;
const MAX_LINES: usize = 250_000;

fn sizes(git: &Git<'_>, old: Option<&str>, new: Option<&str>) -> Result<[Option<u64>; 2]> {
    let mut request = String::new();
    let mut sizes = [None; 2];
    for id in [old, new].into_iter().flatten() {
        request.push_str(id);
        request.push('\n');
    }
    if request.is_empty() {
        return Ok(sizes);
    }
    let out = git.input(
        &["cat-file", "--batch-check=%(objecttype) %(objectsize)"],
        request.as_bytes(),
    )?;
    let mut rows = text(&out)?.lines();
    for (side, id) in sizes.iter_mut().zip([old, new]) {
        if id.is_some() {
            let bytes = rows
                .next()
                .and_then(|s| s.strip_prefix("blob "))
                .ok_or_else(malformed)?;
            *side = Some(bytes.parse().map_err(|_| malformed())?);
        }
    }
    if rows.next().is_some() {
        return Err(malformed());
    }
    Ok(sizes)
}

fn no_index(git: &Git<'_>, args: &[&str]) -> Result<Vec<u8>> {
    let output = git.raw(args, &[])?;
    // --no-index 隐含 --exit-code，1 表示文件不同。
    if output.status == 1 && !output.stdout.is_empty() {
        return Ok(output.stdout);
    }
    checked(output)
}

pub fn diff(
    exec: &dyn RemoteExecutor,
    root: &str,
    path: &str,
    scope: DiffScope,
    full: bool,
    ignore_ws: bool,
    encoding: DiffEncodingChoice,
) -> Result<FileDiff> {
    check_path(path)?;
    let git = Git::new(exec, root)?;
    let status = Status::read(&git)?;
    if status.lossy {
        return Err(error(messages::ENCODING));
    }
    let entry = status
        .files
        .get(path)
        .ok_or_else(|| error(messages::PATH))?;
    let change = match scope {
        DiffScope::Staged => entry.change.staged.as_ref(),
        DiffScope::Unstaged => entry.change.unstaged.as_ref(),
    }
    .ok_or_else(|| error(messages::PATH))?;
    let untracked = *change == ChangeState::Untracked;
    let mut args = vec!["diff"];
    let sides = if scope == DiffScope::Staged {
        args.push("--cached");
        if entry.submodule {
            [None, None]
        } else {
            sizes(
                &git,
                entry.head_blob.as_deref(),
                entry.index_blob.as_deref(),
            )?
        }
    } else {
        if untracked {
            args.push("--no-index");
        }
        if *change == ChangeState::Conflicted {
            args.push("--ours");
        }
        if entry.submodule {
            [None, None]
        } else {
            let old = if untracked {
                None
            } else {
                entry.index_blob.as_deref()
            };
            let [old, _] = sizes(&git, old, None)?;
            let new = if *change == ChangeState::Deleted {
                None
            } else {
                Some(git.regular_file_size(path)?)
            };
            [old, new]
        }
    };
    let old_path = if *change == ChangeState::Renamed {
        entry.old_path.as_deref()
    } else {
        None
    };
    Request {
        path,
        scope,
        full,
        ignore_ws,
        encoding,
        untracked,
        sides,
        old_path,
    }
    .load(&git, &args, None)
}

pub fn commit_diff(
    exec: &dyn RemoteExecutor,
    root: &str,
    oid: &str,
    path: &str,
    full: bool,
    ignore_ws: bool,
    encoding: DiffEncodingChoice,
) -> Result<FileDiff> {
    check_path(path)?;
    let git = Git::new(exec, root)?;
    let delta = deltas(&git, oid)?
        .into_iter()
        .find(|d| d.file.path == path)
        .ok_or_else(|| error(messages::PATH))?;
    let sides = sizes(&git, delta.old_blob.as_deref(), delta.new_blob.as_deref())?;
    Request {
        path,
        scope: DiffScope::Staged,
        full,
        ignore_ws,
        encoding,
        untracked: false,
        sides,
        old_path: delta.file.old_path.as_deref(),
    }
    .load(&git, SHOW, Some(oid))
}

struct Request<'a> {
    path: &'a str,
    old_path: Option<&'a str>,
    scope: DiffScope,
    full: bool,
    ignore_ws: bool,
    encoding: DiffEncodingChoice,
    untracked: bool,
    sides: [Option<u64>; 2],
}

// --numstat -z 的重命名和 --no-index 记录把两个路径放在空路径字段之后。
// 冲突文件的 --ours 可能重复报告同一路径，须逐条核对，不能只检查记录数。
fn check_numstat(data: &[u8], old_path: Option<&str>, path: &str) -> Result<bool> {
    let mut rows = records(data)?;
    let mut binary = false;
    while let Some(row) = rows.next() {
        let (added, rest) = text(row)?.split_once('\t').ok_or_else(malformed)?;
        let (removed, name) = rest.split_once('\t').ok_or_else(malformed)?;
        if added == "-" && removed == "-" {
            binary = true;
        } else if added.parse::<u64>().is_err() || removed.parse::<u64>().is_err() {
            return Err(malformed());
        }
        let pair = if name.is_empty() {
            let from = text(rows.next().ok_or_else(malformed)?)?;
            let to = text(rows.next().ok_or_else(malformed)?)?;
            (Some(from), to)
        } else {
            (None, name)
        };
        if pair != (old_path, path) {
            return Err(error(messages::PATH));
        }
    }
    Ok(binary)
}

impl Request<'_> {
    fn load(self, git: &Git<'_>, command: &[&str], id: Option<&str>) -> Result<FileDiff> {
        let [old_size, new_size] = self.sides;
        let max_size = self.sides.into_iter().flatten().max().unwrap_or(0);
        if self.full && max_size > FULL_FILE_MAX_BYTES {
            return Err(error(domain::FULL_FILE_TOO_LARGE));
        }
        let binary_extension = path_has_binary_extension(self.path);
        if max_size > MAX_PATCH as u64 && !binary_extension {
            return Err(error(messages::DIFF_LIMIT));
        }
        let context = format!("--unified={}", diff_context_lines(self.full));
        let worktree_path = format!("./{}", self.path);
        let (old_path, path) = if self.untracked {
            (Some("/dev/null"), worktree_path.as_str())
        } else {
            (self.old_path, self.path)
        };
        let run = |patch: bool| {
            let mut args = vec!["--literal-pathspecs", "-c", "core.bigFileThreshold=16m"];
            args.extend_from_slice(command);
            args.extend([
                "--numstat",
                "-z",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-relative",
                "--find-renames",
                "--submodule=short",
            ]);
            // --unified 本身就会启用补丁，预检时也必须省略。
            if patch {
                args.extend([
                    "--patch",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    "--output-indicator-new=+",
                    "--output-indicator-old=-",
                    "--output-indicator-context= ",
                    context.as_str(),
                ]);
            }
            if self.ignore_ws {
                args.push("--ignore-all-space");
            }
            if let Some(commit) = id {
                args.push(commit);
            }
            args.push("--");
            if let Some(old) = old_path {
                args.push(old);
            }
            args.push(path);
            if self.untracked {
                no_index(git, &args)
            } else {
                git.run(&args)
            }
        };
        // literal 路径仍会递归匹配同名目录。先核对统计，避免取回其他文件的补丁。
        let stat = if binary_extension {
            Vec::new()
        } else {
            run(false)?
        };
        let is_binary = binary_extension || check_numstat(&stat, old_path, path)?;
        let output;
        let patch: &[u8] = if is_binary || stat.is_empty() {
            &[]
        } else {
            output = run(true)?;
            if output.len() > MAX_PATCH {
                return Err(error(messages::DIFF_LIMIT));
            }
            // 两次命令之间索引或工作树可能发生变化。统计须完整相同，后接额外的 NUL。
            output
                .strip_prefix(stat.as_slice())
                .and_then(|rest| rest.strip_prefix(&[0]))
                .ok_or_else(|| error(messages::STALE))?
        };
        let is_binary = is_binary || patch.contains(&0);
        let (lines, encoding) = parse_patch(
            if is_binary { &[] } else { patch },
            self.encoding,
            self.full,
        )?;
        Ok(FileDiff {
            path: self.path.to_owned(),
            scope: self.scope,
            untracked: self.untracked,
            is_binary,
            old_size,
            new_size,
            encoding,
            lines,
        })
    }
}

fn range(field: &[u8], sign: u8) -> Result<(u32, u32)> {
    let mut fields = field
        .strip_prefix(&[sign])
        .ok_or_else(malformed)?
        .split(|&b| b == b',');
    let start = text(fields.next().ok_or_else(malformed)?)?
        .parse()
        .map_err(|_| malformed())?;
    let len = text(fields.next().unwrap_or(b"1"))?
        .parse()
        .map_err(|_| malformed())?;
    if fields.next().is_some() {
        return Err(malformed());
    }
    Ok((start, len))
}

fn consume((line, remaining): &mut (u32, u32)) -> Result<u32> {
    let current = *line;
    *remaining = remaining.checked_sub(1).ok_or_else(malformed)?;
    *line = line.checked_add(1).ok_or_else(malformed)?;
    Ok(current)
}

pub(super) fn parse_patch(
    patch: &[u8],
    requested: DiffEncodingChoice,
    full: bool,
) -> Result<(Vec<DiffLine>, DiffEncodingInfo)> {
    let mut sample = Vec::new();
    let mut in_hunk = false;
    for row in patch.split_inclusive(|&b| b == b'\n') {
        if row.starts_with(b"@@ ") {
            in_hunk = true;
            continue;
        }
        if in_hunk && matches!(row.first(), Some(b'+' | b'-' | b' ')) {
            sample.extend_from_slice(
                &row[1..row.len().min(DIFF_ENCODING_SAMPLE_LIMIT - sample.len() + 1)],
            );
            if sample.len() == DIFF_ENCODING_SAMPLE_LIMIT {
                break;
            }
        }
    }
    let (resolved, decoder) = resolve_diff_encoding(requested, &sample);
    let mut lossy = false;
    let mut lines = Vec::new();
    let (mut old, mut new) = ((0u32, 0u32), (0u32, 0u32));
    let mut hunk_index = 0;
    let mut sizes = [0u64; 2];
    for row in patch.split_inclusive(|&b| b == b'\n') {
        if lines.len() >= MAX_LINES {
            return Err(error(if full {
                domain::FULL_FILE_TOO_LARGE
            } else {
                messages::DIFF_LIMIT
            }));
        }
        let mut old_lineno = None;
        let mut new_lineno = None;
        let mut body = row;
        let kind = if row.starts_with(b"@@ ") {
            if old.1 != 0 || new.1 != 0 {
                return Err(malformed());
            }
            let mut fields = row[3..].split(|&b| b == b' ');
            old = range(fields.next().ok_or_else(malformed)?, b'-')?;
            new = range(fields.next().ok_or_else(malformed)?, b'+')?;
            if !fields.next().is_some_and(|s| s.starts_with(b"@@")) {
                return Err(malformed());
            }
            hunk_index += 1;
            DiffLineKind::Header
        } else if old.1 != 0 || new.1 != 0 {
            if row.starts_with(b"\\ ") {
                continue;
            }
            body = &row[1..];
            match row[0] {
                b'+' => {
                    new_lineno = Some(consume(&mut new)?);
                    DiffLineKind::Added
                }
                b'-' => {
                    old_lineno = Some(consume(&mut old)?);
                    DiffLineKind::Removed
                }
                b' ' => {
                    old_lineno = Some(consume(&mut old)?);
                    new_lineno = Some(consume(&mut new)?);
                    DiffLineKind::Context
                }
                _ => return Err(malformed()),
            }
        } else {
            if row.starts_with(b"\\ ") {
                continue;
            }
            DiffLineKind::Header
        };
        for (size, number) in sizes.iter_mut().zip([old_lineno, new_lineno]) {
            if number.is_some() {
                *size += body.len() as u64;
            }
            if full && *size > FULL_FILE_MAX_BYTES {
                return Err(error(domain::FULL_FILE_TOO_LARGE));
            }
        }
        let (content, bad) = decode_diff_line(body, decoder);
        lossy |= bad;
        lines.push(DiffLine {
            kind,
            old_lineno,
            new_lineno,
            hunk_index,
            content: expand_tabs_for_display(&content).into_owned(),
        });
    }
    if old.1 != 0 || new.1 != 0 {
        return Err(malformed());
    }
    Ok((
        lines,
        DiffEncodingInfo {
            requested,
            resolved,
            lossy,
        },
    ))
}
