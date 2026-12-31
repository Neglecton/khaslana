//! 只在 Wiki 后台任务收尾时写一条定长摘要。跨仓库共用当前和上一次日志，锁忙或写入失败不影响生成。
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;

use super::agent::WikiGenerationStats;

const FILE_BYTES: u64 = 256 * 1024;
const CURRENT: &str = "wiki.jsonl";
const PREVIOUS: &str = "wiki.jsonl.1";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity { Plan, Overview, Page, Symbol, Apply, File, Batch, Assessment }

#[derive(Clone, Copy)]
pub enum Status { Success, Cancelled, Failed(Option<&'static str>), Panic }

impl Status {
    pub fn from_result<T>(result: &crate::types::Result<Option<T>>, cancelled: bool) -> Self {
        match result {
            _ if cancelled => Self::Cancelled,
            Ok(Some(_)) => Self::Success,
            Ok(None) => Self::Cancelled,
            Err(err) => Self::Failed(err.message_key()),
        }
    }
}

fn reason(value: Option<&str>) -> Option<&str> {
    value.filter(|s| matches!(*s, "repeated_results" | "provider_loop" | "empty" | "no_final_answer"
        | "context_window" | "output_limit" | "request" | "rounds" | "calls" | "pairing" | "history" | "result_chars"))
}

/// 不接收仓库标识、请求参数或错误详情，防止上游在错误文本中回显源码或凭据。
pub fn record(data_dir: &Path, job: u64, activity: Activity, elapsed: Duration, status: Status, stats: Option<&WikiGenerationStats>) {
    let (status, key) = match status {
        Status::Success => ("success", None),
        Status::Cancelled => ("cancelled", None),
        Status::Failed(key) => ("failed", key),
        Status::Panic => ("panic", None),
    };
    let key = key.filter(|s| s.len() <= 100 && ["ai.", "wiki.", "domain."].iter().any(|prefix| s.starts_with(prefix))
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')));
    let mut row = json!({"time":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "version":env!("CARGO_PKG_VERSION"), "job":job, "activity":activity, "status":status, "error":key,
        "elapsed_ms":elapsed.as_millis() as u64});
    if let Some(s) = stats {
        let tools: Vec<_> = s.recent_tools.iter().copied().filter(|t| matches!(*t,
            "read_lines" | "search_text" | "search_files" | "get_file_tree" | "get_project_context" | "query_json"
            | "query_xml" | "search_document" | "find_references" | "search_symbols" | "get_symbol_detail"
            | "trace_path" | "check_index_coverage")).take(4).collect();
        row["usage"] = json!({"requests":s.requests, "rounds":s.rounds, "calls":s.calls, "retries":s.retries,
            "result_chars":s.result_chars, "peak_tokens_estimate":s.estimated_tokens, "repeated_rounds":s.repeated_rounds,
            "tool_errors":s.tool_errors, "recent_tools":tools, "finish":reason(s.finish_reason.as_deref()),
            "failure":reason(s.failure_reason.as_deref())});
    }
    let mut line = row.to_string();
    line.push('\n');
    if line.len() <= 2048 { let _ = append(data_dir, line.as_bytes(), FILE_BYTES); }
}

fn append(data_dir: &Path, line: &[u8], limit: u64) -> io::Result<()> {
    if line.len() as u64 > limit { return Ok(()); }
    let dir = data_dir.join("logs");
    let checked = |path: &Path, directory| super::store::check_entry(path, directory)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    if !checked(&dir, true)? { fs::create_dir(&dir)?; }
    let lock = dir.join("wiki.lock");
    checked(&lock, false)?;
    let guard = File::options().create(true).truncate(false).read(true).write(true).open(&lock)?;
    guard.try_lock().map_err(io::Error::from)?;
    let current = dir.join(CURRENT);
    let previous = dir.join(PREVIOUS);
    let exists = checked(&current, false)?;
    let backup = checked(&previous, false)?;
    let size = if exists { current.metadata()?.len() } else { 0 };
    let rotate = size > limit - line.len() as u64;
    if backup && (rotate || previous.metadata()?.len() > limit) { fs::remove_file(&previous)?; }
    if size > limit { fs::remove_file(&current)?; }
    else if rotate { fs::rename(&current, &previous)?; }
    File::options().append(true).create(true).open(current)?.write_all(line)
}

#[cfg(test)]
#[path = "../tests/wiki/diagnostics.rs"]
mod tests;
