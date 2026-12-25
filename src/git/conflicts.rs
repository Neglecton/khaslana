use crate::types::domain_ui_resources;
use std::fs;
use std::path::Path;
use std::str;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{BIG5, Encoding, GB18030, GBK, UTF_8, WINDOWS_1252};
use git2::build::CheckoutBuilder;
use git2::{ErrorCode, MergeFileOptions, Repository};

#[path = "conflicts/side_ranges.rs"]
mod side_ranges;

use super::{GitService, ensure_worktree_relative_path, path_to_git, remove_worktree_path};
use crate::{
    ConflictBlock, ConflictBlockStatus, ConflictDraftStatus, ConflictFileKind, ConflictFileView,
    ConflictResolutionSide, ExternalMergeSettings, GitError, OperationEvent, RepositorySnapshot,
    Result, external_merge,
};

impl GitService {
    pub fn conflict_file_view(&self, repo: &Repository, path: &Path) -> Result<ConflictFileView> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_READ_CONFLICT_DETAILS))?;
        let git_path = path_to_git(path);

        if repo
            .index()?
            .conflict_get(path)
            .is_err_and(|err| err.code() == ErrorCode::NotFound)
        {
            let workdir = repo
                .workdir()
                .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE, &[])))?;
            let raw = fs::read(workdir.join(path))?;
            let content = String::from_utf8_lossy(&raw);
            if !super::stash::has_complete_conflict_markers(&content) {
                return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THIS_FILE_HAS_NO_CONFLICTS, &[("git_path", &format!("{}", git_path))])));
            }
            return Ok(ConflictFileView {
                path: git_path,
                kind: ConflictFileKind::WorktreeOnly,
                encoding: None,
                draft: String::new(),
                ours_text: String::new(),
                theirs_text: String::new(),
                blocks: Vec::new(),
                draft_status: ConflictDraftStatus::Clean,
                fallback_reason: Some(crate::ui_i18n::encode(
                    domain_ui_resources::RESTORING_THE_STASH_WROTE_CONFLICT_MARKERS_TO_THE_WORKING_TREE_BUT_THE_GIT_INDEX_HAS,
                    &[],
                )),
            });
        }

        match diff3_merge_text(repo, path)? {
            ConflictMergeText::Unsupported => Ok(ConflictFileView {
                path: git_path,
                kind: ConflictFileKind::Unsupported,
                encoding: None,
                draft: String::new(),
                ours_text: String::new(),
                theirs_text: String::new(),
                blocks: Vec::new(),
                draft_status: ConflictDraftStatus::Clean,
                fallback_reason: Some(crate::ui_i18n::encode(
                    domain_ui_resources::THREE_WAY_TEXT_IS_MISSING_FOR_THIS_CONFLICT_USE_THE_QUICK_RESOLUTION_BUTTONS,
                    &[],
                )),
            }),
            ConflictMergeText::Binary => Ok(ConflictFileView {
                path: git_path,
                kind: ConflictFileKind::Binary,
                encoding: None,
                draft: String::new(),
                ours_text: String::new(),
                theirs_text: String::new(),
                blocks: Vec::new(),
                draft_status: ConflictDraftStatus::Clean,
                fallback_reason: Some(crate::ui_i18n::encode(
                    domain_ui_resources::THE_TEXT_MERGE_EDITOR_CANNOT_OPEN_THIS_CONFLICT_FILE,
                    &[],
                )),
            }),
            ConflictMergeText::Text(merged_bytes) => {
                // diff3 的上下文已经合入两侧非冲突修改，不能冒充原始版本。
                // 三栏必须从索引 blob 读取原文，再以 diff 行映射定位各冲突块。
                let conflict = conflict_for_path(&repo.index()?, path)?;
                let read_stage_bytes = |entry: Option<&git2::IndexEntry>| -> Result<Vec<u8>> {
                    let entry = entry.ok_or_else(|| {
                        GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
                            domain_ui_resources::THE_CONFLICT_STAGE_IS_NO_LONGER_VALID,
                            &[],
                        ))
                    })?;
                    Ok(repo.find_blob(entry.id)?.content().to_vec())
                };
                let ancestor_bytes = read_stage_bytes(conflict.ancestor.as_ref())?;
                let ours_bytes = read_stage_bytes(conflict.our.as_ref())?;
                let theirs_bytes = read_stage_bytes(conflict.their.as_ref())?;

                // 编码探测以三方原始 blob 为准，保证与保存回写时的探测结果严格一致；
                // 若无法安全无损解码（如混编码冲突），返回降级视图而非 Err，保留 IDEA 与整文件解决入口。
                let Some(encoding) = detect_conflict_text_encoding(&[
                    &ancestor_bytes,
                    &ours_bytes,
                    &theirs_bytes,
                ]) else {
                    return Ok(encoding_fallback_conflict_view(git_path));
                };
                let (Some(merged_text), Some(ours_text), Some(theirs_text)) = (
                    decode_conflict_bytes_lossless(&merged_bytes, encoding),
                    decode_conflict_bytes_lossless(&ours_bytes, encoding),
                    decode_conflict_bytes_lossless(&theirs_bytes, encoding),
                ) else {
                    return Ok(encoding_fallback_conflict_view(git_path));
                };

                let (draft, projected_ours, projected_theirs, mut blocks) =
                    parse_diff3_conflict_text(&merged_text)?;
                side_ranges::map_side_ranges(&projected_ours, &ours_text, &mut blocks, true)?;
                side_ranges::map_side_ranges(&projected_theirs, &theirs_text, &mut blocks, false)?;

                Ok(ConflictFileView {
                    path: git_path,
                    kind: ConflictFileKind::Text,
                    encoding: Some(conflict_encoding_label(encoding).to_string()),
                    draft,
                    ours_text,
                    theirs_text,
                    blocks,
                    draft_status: ConflictDraftStatus::Clean,
                    fallback_reason: None,
                })
            }
        }
    }

    /// 读取冲突文件的 diff3 原始文本（带 OURS/BASE/THEIRS 标记），
    /// 供 AI 合并建议构造 prompt 使用。
    pub fn conflict_diff3_text(&self, repo: &Repository, path: &Path) -> Result<String> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_GENERATE_AI_MERGE_SUGGESTIONS))?;
        match diff3_merge_text(repo, path)? {
            ConflictMergeText::Unsupported => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THREE_WAY_TEXT_IS_MISSING_FOR_THIS_CONFLICT_AI_MERGE_SUGGESTIONS_ARE_UNAVAILABLE, &[]))),
            ConflictMergeText::Binary => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::BINARY_CONFLICT_FILES_DO_NOT_SUPPORT_AI_MERGE_SUGGESTIONS_USE_THE_QUICK_RESOLUTION_BU, &[]))),
            ConflictMergeText::Text(bytes) => {
                let conflict = conflict_for_path(&repo.index()?, path)?;
                let encoding = detect_conflict_stage_encoding(repo, &conflict)?;
                encoding
                    .and_then(|enc| decode_conflict_bytes_lossless(&bytes, enc))
                    .ok_or_else(|| {
                        GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
                            domain_ui_resources::UNSUPPORTED_CONFLICT_TEXT_ENCODING_AI_MERGE_UNAVAILABLE,
                            &[],
                        ))
                    })
            }
        }
    }

    pub fn apply_conflict_draft(
        &self,
        repo: &mut Repository,
        path: &Path,
        draft: &str,
    ) -> Result<RepositorySnapshot> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_APPLY_THE_CONFLICT_DRAFT))?;
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::APPLYING_CONFLICT_DRAFT).into()));
        let conflict = conflict_for_path(&repo.index()?, path)?;
        let encoding = detect_conflict_stage_encoding(repo, &conflict)?.unwrap_or(UTF_8);
        super::preflight_worktree_write(repo)?;
        write_conflict_draft_with_encoding(repo, path, draft, encoding)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::CONFLICT_DRAFT_APPLIED_TO_THE_WORKING_TREE).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn apply_conflict_draft_and_resolve(
        &self,
        repo: &mut Repository,
        path: &Path,
        draft: &str,
    ) -> Result<RepositorySnapshot> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_APPLY_AND_RESOLVE_THE_CONFLICT))?;
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::APPLYING_RESULT_AND_MARKING_CONFLICT_AS_RESOLVED).into()));
        let conflict = conflict_for_path(&repo.index()?, path)?;
        let encoding = detect_conflict_stage_encoding(repo, &conflict)?.unwrap_or(UTF_8);
        super::preflight_worktree_write(repo)?;
        write_conflict_draft_with_encoding(repo, path, draft, encoding)?;
        let snapshot = self.mark_conflict_resolved_inner(repo, path)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::CONFLICT_RESULT_APPLIED_AND_MARKED_AS_RESOLVED).into()));
        Ok(snapshot)
    }

    pub fn resolve_conflict_with_intellij_idea(
        &self,
        repo: &mut Repository,
        path: &Path,
    ) -> Result<RepositorySnapshot> {
        self.resolve_conflict_with_intellij_idea_settings(
            repo,
            path,
            &ExternalMergeSettings::default(),
        )
    }

    pub fn resolve_conflict_with_intellij_idea_settings(
        &self,
        repo: &mut Repository,
        path: &Path,
        settings: &ExternalMergeSettings,
    ) -> Result<RepositorySnapshot> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_RESOLVE_CONFLICTS_USING_INTELLIJ_IDEA))?;
        self.progress.emit(OperationEvent::Started(
            crate::ui_i18n::text(domain_ui_resources::WAITING_FOR_INTELLIJ_IDEA_TO_FINISH_MERGING).into(),
        ));
        conflict_for_path(&repo.index()?, path)?;
        super::preflight_worktree_write(repo)?;
        let result = external_merge::run_intellij_idea_merge_with_settings(repo, path, settings)?;
        // 等待外部编辑器期间，父仓库 HEAD 或子仓库配置可能已改变。
        super::preflight_worktree_write(repo)?;
        write_conflict_result_bytes(repo, path, &result)?;
        let snapshot = self.mark_conflict_resolved_inner(repo, path)?;
        self.progress.emit(OperationEvent::Finished(
            crate::ui_i18n::text(domain_ui_resources::INTELLIJ_IDEA_MERGE_RESULT_APPLIED).into(),
        ));
        Ok(snapshot)
    }

    pub fn resolve_conflict_with_side(
        &self,
        repo: &mut Repository,
        path: &Path,
        side: ConflictResolutionSide,
    ) -> Result<RepositorySnapshot> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_RESOLVE_THE_CONFLICT))?;
        let label = match side {
            ConflictResolutionSide::Ours => crate::ui_i18n::text(domain_ui_resources::CURRENT_VERSION),
            ConflictResolutionSide::Theirs => crate::ui_i18n::text(domain_ui_resources::INCOMING_VERSION),
        };
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::RESOLVING_CONFLICT_USING_THE, &[("label", &format!("{}", label))])));

        let mut index = repo.index()?;
        let conflict = conflict_for_path(&index, path)?;
        super::preflight_worktree_write(repo)?;
        let selected_entry = match side {
            ConflictResolutionSide::Ours => conflict.our.as_ref(),
            ConflictResolutionSide::Theirs => conflict.their.as_ref(),
        };

        if selected_entry.is_some() {
            let mut checkout = CheckoutBuilder::new();
            checkout
                .force()
                .path(path)
                .disable_pathspec_match(true)
                .update_index(false);
            match side {
                ConflictResolutionSide::Ours => {
                    checkout.use_ours(true);
                }
                ConflictResolutionSide::Theirs => {
                    checkout.use_theirs(true);
                }
            }
            super::worktree_compat::checkout_index_preserving_locked_directories(
                repo,
                Some(&mut index),
                &mut checkout,
            )?;
            drop(index);
            let snapshot = self.mark_conflict_resolved_inner(repo, path)?;
            self.progress
                .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::CONFLICT_RESOLVED_USING_THE, &[("label", &format!("{}", label))])));
            return Ok(snapshot);
        }

        remove_worktree_path(repo, path)?;
        index.conflict_remove(path)?;
        let _ = index.remove_path(path);
        index.write()?;
        drop(index);
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::CONFLICT_RESOLVED_USING_THE, &[("label", &format!("{}", label))])));
        self.snapshot_after_operation(repo)
    }

    pub fn mark_conflict_resolved(
        &self,
        repo: &mut Repository,
        path: &Path,
    ) -> Result<RepositorySnapshot> {
        ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_MARK_THE_CONFLICT_AS_RESOLVED))?;
        super::preflight_worktree_write(repo)?;
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::MARKING_CONFLICT_AS_RESOLVED).into()));
        let snapshot = self.mark_conflict_resolved_inner(repo, path)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::CONFLICT_MARKED_AS_RESOLVED).into()));
        Ok(snapshot)
    }

    fn mark_conflict_resolved_inner(
        &self,
        repo: &mut Repository,
        path: &Path,
    ) -> Result<RepositorySnapshot> {
        let mut index = repo.index()?;
        conflict_for_path(&index, path)?;

        let workdir = repo
            .workdir()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE_CANNOT_MARK_CONFLICTS_AS_RESOLVED, &[])))?;
        let full_path = workdir.join(path);
        match fs::symlink_metadata(&full_path) {
            Ok(metadata) => {
                if metadata.is_dir() && !metadata.file_type().is_symlink() {
                    return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CONFLICT_PATH_IS_A_DIRECTORY_IT_CANNOT_BE_MARKED_AS_RESOLVED, &[])));
                }
                index.conflict_remove(path)?;
                index.add_path(path)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                index.conflict_remove(path)?;
                let _ = index.remove_path(path);
            }
            Err(err) => return Err(GitError::Io(err)),
        }
        index.write()?;
        drop(index);
        self.snapshot_after_operation(repo)
    }
}

fn conflict_for_path(index: &git2::Index, path: &Path) -> Result<git2::IndexConflict> {
    index.conflict_get(path).map_err(|err| {
        if err.code() == ErrorCode::NotFound {
            GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THIS_FILE_HAS_NO_CONFLICTS_2, &[("value0", &format!("{}", path_to_git(path)))]))
        } else {
            GitError::Git(err)
        }
    })
}

/// `diff3_merge_text` 的加载结果：三方文本可用 / 缺三方条目 / 二进制。
enum ConflictMergeText {
    /// 带 OURS/BASE/THEIRS 标记的合并原始字节（UTF-8 判定留给调用方，
    /// 便于按场景给出不同文案）。
    Text(Vec<u8>),
    Unsupported,
    Binary,
}

/// 守卫并生成冲突文件的 diff3 合并文本：
/// 三方 index 条目齐全且均为文本 blob 时，返回带
/// `<<<<<<< OURS / ||||||| BASE / ======= / >>>>>>> THEIRS` 标记的合并文本。
fn diff3_merge_text(repo: &Repository, path: &Path) -> Result<ConflictMergeText> {
    let index = repo.index()?;
    let conflict = conflict_for_path(&index, path)?;

    let (Some(ancestor), Some(ours), Some(theirs)) = (
        conflict.ancestor.as_ref(),
        conflict.our.as_ref(),
        conflict.their.as_ref(),
    ) else {
        return Ok(ConflictMergeText::Unsupported);
    };

    if [ancestor, ours, theirs]
        .into_iter()
        .any(|entry| entry.mode == 0 || blob_is_binary(repo, entry).unwrap_or(true))
    {
        return Ok(ConflictMergeText::Binary);
    }

    let mut options = MergeFileOptions::new();
    options
        .style_diff3(true)
        .ancestor_label("BASE")
        .our_label("OURS")
        .their_label("THEIRS");
    let merged = repo.merge_file_from_index(ancestor, ours, theirs, Some(&mut options))?;
    Ok(ConflictMergeText::Text(merged.content().to_vec()))
}

fn encoding_fallback_conflict_view(git_path: String) -> ConflictFileView {
    ConflictFileView {
        path: git_path,
        kind: ConflictFileKind::Unsupported,
        encoding: None,
        draft: String::new(),
        ours_text: String::new(),
        theirs_text: String::new(),
        blocks: Vec::new(),
        draft_status: ConflictDraftStatus::Clean,
        fallback_reason: Some(crate::ui_i18n::encode(
            domain_ui_resources::CONFLICT_TEXT_ENCODING_UNSUPPORTED_USE_EXTERNAL_OR_QUICK_RESOLUTION,
            &[],
        )),
    }
}

fn conflict_encoding_label(encoding: &'static Encoding) -> &'static str {
    if encoding == UTF_8 {
        "UTF-8"
    } else if encoding == GB18030 || encoding == GBK {
        "GB18030/GBK"
    } else if encoding == BIG5 {
        "Big5"
    } else {
        encoding.name()
    }
}

fn detect_conflict_stage_encoding(
    repo: &Repository,
    conflict: &git2::IndexConflict,
) -> Result<Option<&'static Encoding>> {
    let mut blobs = Vec::with_capacity(3);
    for entry in [&conflict.ancestor, &conflict.our, &conflict.their]
        .into_iter()
        .flatten()
    {
        if entry.mode != 0 && !entry.id.is_zero() {
            blobs.push(repo.find_blob(entry.id)?.content().to_vec());
        }
    }
    if blobs.is_empty() {
        return Ok(Some(UTF_8));
    }
    let samples: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
    Ok(detect_conflict_text_encoding(&samples))
}

/// 识别带有强烈 UTF-8 特征的非 ASCII 样本，避免一侧 UTF-8、另一侧传统编码的
/// 混编码冲突被强行按传统编码解码成乱码。
fn has_strong_utf8_signal(bytes: &[u8]) -> bool {
    if bytes.is_ascii() {
        return false;
    }
    let Ok(text) = str::from_utf8(bytes) else {
        return false;
    };
    text.starts_with('\u{FEFF}')
        || text.chars().any(|ch| ch >= '\u{0800}')
        || text.chars().filter(|ch| !ch.is_ascii()).count() >= 3
}

/// 严格解码并校验无损回写能力：不能出现 U+FFFD，且重新编码时不能产生不可映射字符。
fn decode_conflict_bytes_lossless(bytes: &[u8], encoding: &'static Encoding) -> Option<String> {
    if encoding == UTF_8 {
        return str::from_utf8(bytes).ok().map(str::to_owned);
    }
    if encoding.output_encoding() != encoding {
        return None;
    }
    let decoded = encoding.decode_without_bom_handling_and_without_replacement(bytes)?;
    let (_, _, had_unmappable) = encoding.encode(&decoded);
    if had_unmappable {
        return None;
    }
    Some(decoded.into_owned())
}

fn all_samples_lossless(samples: &[&[u8]], encoding: &'static Encoding) -> bool {
    samples
        .iter()
        .all(|bytes| decode_conflict_bytes_lossless(bytes, encoding).is_some())
}

/// 统计双高字节（>= 0xA1, >= 0xA1）解码为 CJK 汉字或中文标点的数量。
/// 仅在已确认无损解码的前提下调用，用于把仅含少量中文的配置文件从 chardetng
/// 默认回退的 Windows-1252 中区分出来，同时不误判德/法语重音字母（如 `ü` + `n`）。
fn double_high_byte_cjk_score(samples: &[&[u8]], encoding: &'static Encoding) -> usize {
    let mut score = 0usize;
    for &bytes in samples {
        let mut i = 0;
        while i < bytes.len() {
            let b0 = bytes[i];
            if b0 < 0x80 {
                i += 1;
                continue;
            }
            if encoding == GB18030
                && i + 3 < bytes.len()
                && (0x30..=0x39).contains(&bytes[i + 1])
            {
                i += 4;
                continue;
            }
            if i + 1 < bytes.len() {
                if b0 >= 0xA1
                    && bytes[i + 1] >= 0xA1
                    && let Some(decoded) =
                        encoding.decode_without_bom_handling_and_without_replacement(&bytes[i..i + 2])
                    && decoded.chars().count() == 1
                    && decoded.chars().all(|ch| {
                        matches!(
                            ch as u32,
                            0x3000..=0x303F
                                | 0x3400..=0x4DBF
                                | 0x4E00..=0x9FFF
                                | 0xF900..=0xFAFF
                                | 0xFF00..=0xFFEF
                        )
                    })
                {
                    score += 1;
                }
                i += 2;
            } else {
                i += 1;
            }
        }
    }
    score
}

fn detect_conflict_text_encoding(samples: &[&[u8]]) -> Option<&'static Encoding> {
    if samples.iter().all(|bytes| str::from_utf8(bytes).is_ok()) {
        return Some(UTF_8);
    }
    if samples.iter().any(|bytes| has_strong_utf8_signal(bytes)) {
        return None;
    }

    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    for &bytes in samples {
        detector.feed(bytes, false);
    }
    detector.feed(&[], true);
    let guessed = detector.guess(None, Utf8Detection::Deny);

    if guessed == GB18030 || guessed == GBK {
        if all_samples_lossless(samples, GB18030) {
            return Some(GB18030);
        }
    } else if guessed == BIG5 {
        if all_samples_lossless(samples, BIG5) {
            return Some(BIG5);
        }
    } else if guessed == WINDOWS_1252 || guessed == UTF_8 {
        let gb18030_score = if all_samples_lossless(samples, GB18030) {
            double_high_byte_cjk_score(samples, GB18030)
        } else {
            0
        };
        let big5_score = if all_samples_lossless(samples, BIG5) {
            double_high_byte_cjk_score(samples, BIG5)
        } else {
            0
        };
        if gb18030_score >= big5_score && gb18030_score > 0 {
            return Some(GB18030);
        }
        if big5_score > 0 {
            return Some(BIG5);
        }
        if guessed == WINDOWS_1252 && all_samples_lossless(samples, WINDOWS_1252) {
            return Some(WINDOWS_1252);
        }
    } else if all_samples_lossless(samples, guessed) {
        return Some(guessed);
    }

    for fallback in [GB18030, BIG5] {
        if all_samples_lossless(samples, fallback)
            && double_high_byte_cjk_score(samples, fallback) > 0
        {
            return Some(fallback);
        }
    }
    None
}

fn encode_conflict_draft(draft: &str, encoding: &'static Encoding) -> Result<Vec<u8>> {
    if encoding == UTF_8 {
        return Ok(draft.as_bytes().to_vec());
    }
    let (encoded, _, had_unmappable) = encoding.encode(draft);
    if had_unmappable {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::CONFLICT_DRAFT_CONTAINS_UNMAPPABLE_CHARACTERS_FOR_ENCODING,
            &[("encoding", conflict_encoding_label(encoding))],
        )));
    }
    Ok(encoded.into_owned())
}

fn write_conflict_draft_with_encoding(
    repo: &Repository,
    path: &Path,
    draft: &str,
    encoding: &'static Encoding,
) -> Result<()> {
    let encoded = encode_conflict_draft(draft, encoding)?;
    write_conflict_result_bytes(repo, path, &encoded)
}

fn write_conflict_result_bytes(repo: &Repository, path: &Path, result: &[u8]) -> Result<()> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE_CANNOT_WRITE_CONFLICT_RESULTS, &[])))?;
    let full_path = workdir.join(path);
    if let Some(parent) = full_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(full_path, result)?;
    Ok(())
}

fn blob_is_binary(repo: &Repository, entry: &git2::IndexEntry) -> Result<bool> {
    // 先读 ODB 对象头取体积：超过全文视图阈值的 blob 直接按二进制处理
    // （无法用文本合并编辑器），避免大对象为嗅探 NUL 先整体 inflate 到堆；
    // 小对象才加载内容并只检查前 8KB。
    if let Ok(odb) = repo.odb()
        && let Ok((size, _)) = odb.read_header(entry.id)
        && size as u64 > super::FULL_FILE_MAX_BYTES
    {
        return Ok(true);
    }
    let blob = repo.find_blob(entry.id)?;
    let sample = &blob.content()[..blob.content().len().min(8 * 1024)];
    Ok(sample.contains(&0))
}

/// 去掉行尾 `\n` / `\r\n`，得到标记行比较用的纯文本。
fn trim_line_ending(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

/// 判断是否为 libgit2 生成的冲突分隔标记行。
///
/// 标记是整行的固定文本（`<<<<<<< OURS` 等），必须整行精确匹配而不是
/// `starts_with`——正常内容行完全可能以 `=======` 开头（RST/Markdown
/// 标题下划线、分隔线），前缀匹配会把它误判为块边界，导致三栏解析错位。
fn is_marker_line(line: &str, marker: &str) -> bool {
    trim_line_ending(line) == marker
}

fn parse_diff3_conflict_text(
    content: &str,
) -> Result<(String, String, String, Vec<ConflictBlock>)> {
    let lines = split_lines_preserve_endings(content);
    let mut index = 0;
    let mut draft = String::new();
    let mut ours_text = String::new();
    let mut theirs_text = String::new();
    let mut blocks = Vec::new();

    while index < lines.len() {
        let line = lines[index];
        if !is_marker_line(line, "<<<<<<< OURS") {
            draft.push_str(line);
            ours_text.push_str(line);
            theirs_text.push_str(line);
            index += 1;
            continue;
        }

        index += 1;
        let ours_start = index;
        while index < lines.len() && !is_marker_line(lines[index], "||||||| BASE") {
            index += 1;
        }
        if index >= lines.len() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CONFLICT_TEXT_IS_MISSING_THE_BASE_SEPARATOR, &[])));
        }
        let ours = lines[ours_start..index].concat();

        index += 1;
        let base_start = index;
        while index < lines.len() && !is_marker_line(lines[index], "=======") {
            index += 1;
        }
        if index >= lines.len() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CONFLICT_TEXT_IS_MISSING_THE_MIDDLE_SEPARATOR, &[])));
        }
        let base = lines[base_start..index].concat();

        index += 1;
        let theirs_start = index;
        while index < lines.len() && !is_marker_line(lines[index], ">>>>>>> THEIRS") {
            index += 1;
        }
        if index >= lines.len() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CONFLICT_TEXT_IS_MISSING_THE_THEIRS_END_MARKER, &[])));
        }
        let theirs = lines[theirs_start..index].concat();
        index += 1;

        let start = draft.len();
        let ours_start = ours_text.len();
        let theirs_start = theirs_text.len();
        // IDEA 式结果区以祖先冲突片段起步，无冲突内容仍采用 libgit2 的合并结果。
        draft.push_str(&base);
        ours_text.push_str(&ours);
        theirs_text.push_str(&theirs);
        let end = draft.len();
        blocks.push(ConflictBlock {
            base: Some(base),
            ours,
            theirs,
            start,
            end,
            ours_start,
            ours_end: ours_text.len(),
            theirs_start,
            theirs_end: theirs_text.len(),
            status: ConflictBlockStatus::Unresolved,
            has_manual_edits: false,
        });
    }

    Ok((draft, ours_text, theirs_text, blocks))
}

fn split_lines_preserve_endings(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }

    let mut lines = Vec::new();
    let mut start = 0;
    for (index, ch) in content.char_indices() {
        if ch == '\n' {
            lines.push(&content[start..index + 1]);
            start = index + 1;
        }
    }
    if start < content.len() {
        lines.push(&content[start..]);
    }
    lines
}

#[cfg(test)]
#[path = "../tests/git/conflicts.rs"]
mod tests;
