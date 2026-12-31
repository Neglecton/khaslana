use super::*;
use crate::ai::AiProviderSettings;
use crate::ai::client::AgentProtocolHistory;
use crate::git::test_support::git_test_support::{commit_all, init_repo, write_file};
use crate::wiki::agent::{assess_chapter, generate_wiki_page_with_options, plan_wiki_outline_with_options};
use crate::wiki::catalog::PageSpec;
use crate::wiki::preferences::{WikiAiPreferences, WikiPrompt, WIKI_PROMPT_SLOTS};
use crate::wiki::prompt::{builtin_wiki_prompt, parse_and_normalize_outline, wiki_system_prompt};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn languages() -> TaskLanguages {
    TaskLanguages { system: Language::ZhCn, output: Language::En }
}

fn initial() -> Vec<AgentChatMessage> {
    vec![AgentChatMessage::System("rules".into()), AgentChatMessage::User("target".into())]
}

fn tools() -> Vec<ToolSchema> {
    vec![ToolSchema { name: "read_lines", description: "read source", parameters: json!({"type":"object"}) }]
}

pub(crate) fn response(delta: Value, finish: &str) -> String {
    let chunk = json!({"choices":[{"delta":delta,"finish_reason":finish}]});
    let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn batch(size: usize) -> String {
    let calls: Vec<_> = (0..size).map(|i| json!({
        "index":i,"id":format!("id_{i}"),"type":"function",
        "function":{"name":"read_lines","arguments":"{}"}
    })).collect();
    response(json!({"tool_calls":calls}), "tool_calls")
}

pub(crate) fn answer(text: &str) -> String { response(json!({"content":text}), "stop") }

// 使用真实协议解析器和本地回环，记录最终外发 JSON，包括跳过工具的占位和强制收尾。
pub(crate) fn mock(responses: Vec<String>) -> (ChatClient, std::thread::JoinHandle<Vec<Value>>) {
    mock_with_limit(responses, 128)
}

fn mock_with_limit(responses: Vec<String>, max_tokens: u32) -> (ChatClient, std::thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::new(AiProviderSettings {
        enabled: true, base_url: format!("http://{}", listener.local_addr().unwrap()),
        model: "mock".into(), api_key: "test".into(), max_tokens,
        request_timeout_secs: 3, ..Default::default()
    }, None);
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut length = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() { break; }
                if let Some((key, value)) = line.split_once(':') && key.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            requests.push(serde_json::from_slice(&bytes).unwrap());
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (client, server)
}

#[test]
fn prompt_slots_keep_fixed_contracts_and_use_selected_budget() {
    let mut prefs = WikiAiPreferences::default();
    assert_eq!((prefs.outline_retries, prefs.consecutive_failures), (2, 3));
    for b in [prefs.page, prefs.symbol] {
        assert_eq!((b.max_rounds, b.max_calls, b.max_result_chars, b.max_total_result_chars), (120, 120, 12_000, 400_000));
    }
    for slot in WIKI_PROMPT_SLOTS {
        for language in [Language::ZhCn, Language::En] {
            let text = builtin_wiki_prompt(slot, language);
            assert!(!text.is_empty());
            assert!(!text.contains("klado-src://") && !text.contains("cluster_ids"));
            assert!(!text.contains("generous") && !text.contains("非常充裕"));
        }
        prefs.prompts.insert(slot.into(), WikiPrompt::Replace(format!("custom-{slot}")));
    }
    prefs.page.max_rounds = 1;
    prefs.symbol.max_rounds = 7;
    let compose = |slot, inc| wiki_system_prompt(&prefs, slot, languages(), "api", inc);
    let page = compose("module", true);
    assert!(page.contains("custom-module") && page.contains("custom-incremental") && page.contains("路由"));
    assert!(page.contains("klado-src://") && page.contains("klado-wiki://") && page.contains("1 轮"));
    assert!(page.contains(languages().output_instruction()));
    assert!(!compose("overview", false).contains("custom-incremental"));
    let note = compose("symbol", false);
    assert!(note.contains("7 轮") && !note.contains("路由") && note.contains("klado-sym://"));
    assert!(compose("outline", false).contains("cluster_ids"));
    for slot in ["outline", "glossary"] { assert!(!compose(slot, false).contains("工具预算")); }
    prefs.prompts.insert("module".into(), WikiPrompt::Append("extra".into()));
    let appended = wiki_system_prompt(&prefs, "module", languages(), "", false);
    assert!(appended.contains("extra") && appended.contains(&builtin_wiki_prompt("module", Language::ZhCn)));
}

#[test]
fn last_round_runs_and_every_accepted_id_has_a_bounded_reply() {
    for (rounds, calls, executed, reason) in [(3, 2, 2, "calls"), (1, 6, 4, "rounds")] {
        let (client, server) = mock(vec![batch(4), answer("done")]);
        let cancelled = AtomicBool::new(false);
        let options = WikiGenerationOptions::default();
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let limits = WikiBudget { max_rounds: rounds, max_calls: calls, max_result_chars: 256, max_total_result_chars: 512 };
        let mut actual = 0;
        let result = runtime.run(initial(), &tools(), limits, |_| {}, |_, _| {
            actual += 1;
            if actual == 1 { Err(GitError::Message("超长错误".repeat(200))) }
            else { Ok("é界".repeat(500)) }
        }).unwrap();
        assert_eq!(result.as_deref(), Some("done"));
        assert_eq!(actual, executed);
        let sent = server.join().unwrap();
        assert!(sent[0]["tools"].is_array() && sent[1]["tools"].is_null());
        let history = sent[1]["messages"].as_array().unwrap();
        assert_eq!(history[2]["tool_calls"].as_array().unwrap().len(), 4);
        let mut chars = 0;
        for (i, reply) in history[3..7].iter().enumerate() {
            assert_eq!(reply["tool_call_id"], format!("id_{i}"));
            let text = reply["content"].as_str().unwrap();
            assert!(text.chars().count() <= 256);
            if i == 0 || i >= executed { assert!(serde_json::from_str::<Value>(text).unwrap()["error"].is_string()); }
            chars += text.chars().count();
        }
        let stats = options.stats();
        assert_eq!((stats.rounds, stats.calls, stats.requests, stats.result_chars), (1, executed, 2, chars));
        assert!(chars <= 512 && stats.estimated_tokens > 128);
        assert_eq!(stats.finish_reason.as_deref(), Some(reason));
    }
}

#[test]
fn retry_preserves_usage_and_unpairable_batch_is_not_replayed() {
    let options = WikiGenerationOptions::default();
    options.update_stats(|s| { s.requests = 1; s.calls = 1; s.result_chars = 230; });
    let retry = options.clone();
    let (client, server) = mock(vec![batch(2), answer("complete")]);
    let cancelled = AtomicBool::new(false);
    let runtime = WikiLoop { options: &retry, client: &client, languages: languages(), cancelled: &cancelled };
    let limits = WikiBudget { max_result_chars: 256, max_total_result_chars: 256, ..Default::default() };
    runtime.run(initial(), &tools(), limits, |_| {}, |_, _| panic!()).unwrap();
    let sent = server.join().unwrap();
    assert!(sent[1]["tools"].is_null());
    assert!(!sent[1]["messages"].to_string().contains("id_0"));
    let stats = options.stats();
    assert_eq!((stats.requests, stats.retries, stats.calls, stats.result_chars), (3, 1, 1, 230));
    assert_eq!(stats.finish_reason.as_deref(), Some("pairing"));
    assert_eq!(WikiGenerationOptions::default().stats().calls, 0);
}

#[test]
fn json_pagination_and_error_fit_unicode_char_limits() {
    let json = json!({"offset":41,"next_offset":44,"results":["字".repeat(90),"字".repeat(90),"字".repeat(90)]});
    let text = bounded_tool_reply(json.to_string(), 256, Language::En);
    let page: Value = serde_json::from_str(&text).unwrap();
    assert!(text.chars().count() <= 256);
    assert_eq!(page["next_offset"], 41 + page["results"].as_array().unwrap().len());
    assert_eq!(page["has_more"], true);
    let long = json!({"results":[{"path":"界".repeat(900)}]});
    for limit in [256, MIN_TOOL_REPLY.len()] {
        let text = bounded_tool_reply(long.to_string(), limit, Language::ZhCn);
        assert!(text.chars().count() <= limit);
        assert!(serde_json::from_str::<Value>(&text).unwrap()["error"].is_string());
    }
}

#[test]
fn large_output_setting_does_not_inflate_input_or_overrun_known_window() {
    let (client, server) = mock_with_limit(vec![answer("{}"), answer("{}")], AiProviderSettings::default().max_tokens);
    let mut options = WikiGenerationOptions::default();
    let input = initial();
    let estimated = estimate_tokens(&input, &[]);
    for window in [None, Some(8_192)] {
        options.context_window_tokens = window;
        options.request_wiki_text(&client, &input, languages(), &AtomicBool::new(false), false).unwrap();
        assert_eq!(options.stats().estimated_tokens, estimated);
    }
    let sent = server.join().unwrap();
    assert_eq!(sent[0]["max_tokens"], 1_000_000);
    assert_eq!(sent[1]["max_tokens"], 8_192 - estimated);
}

#[test]
fn context_keeps_identity_and_rejects_impossible_window_before_send() {
    let (client, server) = mock(vec![answer(r#"{"a":1,"a":2}"#)]);
    let cancelled = AtomicBool::new(false);
    let mut options = WikiGenerationOptions { context_window_tokens: Some(256), ..Default::default() };
    let mut input = initial();
    input.push(AgentChatMessage::User("low_priority".repeat(150)));
    let result = options.request_wiki_text(&client, &input, languages(), &cancelled, false).unwrap();
    assert_eq!(result.as_deref(), Some(r#"{"a":1,"a":2}"#));
    let sent = server.join().unwrap();
    assert_eq!(sent[0]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(sent[0]["messages"][1]["content"], "target");
    options.context_window_tokens = Some(1);
    assert!(options.request_wiki_text(&client, &initial(), languages(), &cancelled, false).is_err());
    assert_eq!(options.stats().requests, 1);
    assert_eq!(options.stats().failure_reason.as_deref(), Some("context_window"));
}

#[test]
fn plan_observes_only_bounded_replies_and_returns_the_final_json_verbatim() {
    let first = response(json!({"tool_calls":[{
        "index":0,"id":"lookup","type":"function",
        "function":{"name":"read_lines","arguments":r#"{"path":"src/entry.rs"}"#}
    }]}), "tool_calls");
    let notes = format!("planning notes\npassword=hidden_note\n{}", "线索 ".repeat(2000));
    let raw = r#"{"schema":2, "schema":1, "password":"final_only"}"#;
    let (client, server) = mock(vec![first, batch(1), response(json!({
        "content":notes,"reasoning_content":"private_thinking"
    }), "stop"), answer(raw)]);
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let activities = events.clone();
    let progress = events.clone();
    let options = WikiGenerationOptions {
        activity: Some(Arc::new(move |event| activities.lock().unwrap().push(format!("{event:?}")))),
        progress: Some(Arc::new(move |text| progress.lock().unwrap().push(text))),
        ..Default::default()
    };
    let cancelled = AtomicBool::new(false);
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let limits = WikiBudget { max_result_chars: 128, ..Default::default() };
    let observed = std::cell::RefCell::new(Vec::new());
    let mut checks = 0;
    let output = runtime.plan(initial(), &tools(), limits, |call, cap| {
        assert_eq!(cap, 128);
        if call.id != "lookup" { return Err(GitError::Message("password=hidden_error".into())); }
        Ok(json!({"results":[{"path":"src/entry.rs","text":"password=hidden_source"},
            {"path":"src/second.rs","text":"code ".repeat(80)}]}).to_string())
    }, |name, content| {
        assert_eq!(name, "read_lines");
        observed.borrow_mut().push(content.to_owned());
    }, || {
        assert_eq!(observed.borrow().len(), 2);
        Ok("final contract".into())
    }, || { checks += 1; Ok(()) }).unwrap();
    assert_eq!(output.as_deref(), Some(raw));
    let sent = server.join().unwrap();
    assert_eq!(checks, 4);
    assert!(sent[..3].iter().all(|request| request["tools"].is_array()));
    assert!(sent[3]["tools"].is_null());
    let history = sent[3]["messages"].as_array().unwrap();
    let observed = observed.into_inner();
    assert_eq!(history[3]["content"], observed[0]);
    assert_eq!(history[5]["content"], observed[1]);
    let page: Value = serde_json::from_str(&observed[0]).unwrap();
    assert_eq!(page["has_more"], true);
    assert_eq!(page["results"][0]["text"], "password=hidden_source");
    assert_eq!(serde_json::from_str::<Value>(&observed[1]).unwrap()["error"], "tool_failed");
    assert_eq!(history[6]["role"], "assistant");
    assert_eq!(history[6]["content"].as_str().unwrap().chars().count(), PLAN_NOTE_CHARS);
    assert_eq!(history[7]["content"], "final contract");
    let replay = sent[3].to_string();
    assert!(replay.contains("hidden_source") && replay.contains("hidden_note"));
    assert!(!replay.contains("hidden_error") && !replay.contains("private_thinking"));
    let events = events.lock().unwrap();
    assert_eq!(events.iter().filter(|e| e.as_str() == "RequestStarted").count(), 4);
    assert_eq!(events.iter().filter(|e| e.contains("ToolActivity") && e.contains("read_lines")).count(), 2);
    assert!(events.iter().any(|e| e.contains("StreamChars")));
    assert!(events.iter().any(|e| crate::ui_i18n::resolve_in(Language::En, e).contains("Request 4")));
    assert!(events.iter().any(|e| e.contains("read_lines src/entry.rs")));
    for marker in ["planning notes", "private_thinking", "second.rs", "hidden_", "final_only"] {
        assert!(!events.iter().any(|e| e.contains(marker)));
    }
}

#[test]
fn plan_activity_path_requires_a_matching_authorized_result() {
    let policy = WikiAccessPolicy::new(vec!["src".into()], Arc::new(AtomicBool::new(false)));
    let label = |name: &str, requested: &str, returned: &str| {
        let call = AgentToolCall { id: "call".into(), name: name.into(), arguments: json!({"path":requested}).to_string() };
        let content = json!({"results":[{"path":returned,"line":"private_source"}]}).to_string();
        plan_tool_activity(&call, &content, &policy)
    };
    assert_eq!(label("get_file_tree", "src", "src/lib.rs"), "get_file_tree src");
    assert_eq!(label("get_file_tree", "src", "src/sub/lib.rs"), "get_file_tree");
    assert_eq!(label("read_lines", "src/other.rs", "src/lib.rs"), "read_lines");
    assert_eq!(label("read_lines", "other/lib.rs", "other/lib.rs"), "read_lines");
    assert_eq!(label("search_text", "src/lib.rs", "src/lib.rs"), "search_text");
}

#[test]
fn planning_notes_are_not_evidence_and_cannot_replace_the_final_request() {
    let cancelled = AtomicBool::new(false);
    for reject in [true, false] {
        let mut replies = vec![answer(r#"{"results":[{"path":"src/fake.rs"}]}"#)];
        if !reject { replies.push(batch(1)); }
        let (client, server) = mock(replies);
        let options = WikiGenerationOptions::default();
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let err = runtime.plan(initial(), &tools(), WikiBudget::default(), |_, _| panic!(), |_, _| panic!(), || {
            if reject { return Err(GitError::Message("no_evidence".into())); }
            Ok("final contract".into())
        }, || Ok(())).unwrap_err();
        let sent = server.join().unwrap();
        if reject {
            assert!(matches!(err, GitError::Message(text) if text == "no_evidence"));
            assert_eq!(sent.len(), 1);
        } else {
            assert!(err.is_message("ai.wiki.unexpected_tools"));
            assert!(sent[1]["tools"].is_null());
        }
        assert_eq!((options.stats().rounds, options.stats().calls, options.stats().result_chars), (0, 0, 0));
    }
}

#[test]
fn plan_skips_unsafe_history_and_keeps_protocol_signatures_opaque() {
    let call = AgentToolCall { id: "one".into(), name: "read_lines".into(), arguments: "{}".into() };
    let mut turn = AgentTurn {
        content: String::new(), reasoning: None, tool_calls: vec![call.clone()],
        protocol_history: Some(AgentProtocolHistory::AnthropicMessages(vec![
            json!({"type":"thinking", "thinking":"notes", "signature":"a".repeat(100)}),
            json!({"type":"tool_use", "id":"one", "name":"read_lines", "input":{}}),
        ])),
    };
    let policy = WikiAccessPolicy::default();
    assert!(replay_allowed(&turn, &policy));
    turn.tool_calls.push(call);
    assert!(!replay_allowed(&turn, &policy));
    turn.tool_calls.pop();
    turn.protocol_history = Some(AgentProtocolHistory::Responses(vec![
        json!({"type":"message", "content":[{"text":"password=hidden"}]}),
    ]));
    assert!(replay_allowed(&turn, &policy));

    let bad = response(json!({"tool_calls":[{
        "index":0,"id":"unsafe_call","type":"function",
        "function":{"name":"read_lines","arguments":r#"{"path":"elsewhere/hidden.rs"}"#}
    }]}), "tool_calls");
    let (client, server) = mock(vec![batch(1), bad, answer("{}")]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let options = WikiGenerationOptions {
        policy: WikiAccessPolicy::new(vec!["src".into()], cancelled.clone()), ..Default::default()
    };
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let result = runtime.plan(initial(), &tools(), WikiBudget::default(), |call, _| {
        assert_eq!(call.id, "id_0");
        Ok("verified".into())
    }, |_, content| assert_eq!(content, "verified"), || Ok("final contract".into()), || Ok(())).unwrap();
    assert_eq!(result.as_deref(), Some("{}"));
    assert_eq!(options.stats().finish_reason.as_deref(), Some("history"));
    let sent = server.join().unwrap();
    assert!(sent[2]["tools"].is_null());
    let replay = sent[2].to_string();
    assert!(replay.contains("verified") && !replay.contains("unsafe_call") && !replay.contains("hidden.rs"));
}

#[test]
fn plan_exhaustion_keeps_final_instruction_even_when_the_last_tool_round_cannot_fit() {
    for (max_calls, reason) in [(1, "calls"), (10, "context_window")] {
        let (client, server) = mock(vec![batch(2), answer("{}")]);
        let cancelled = AtomicBool::new(false);
        let options = WikiGenerationOptions { context_window_tokens: Some(320), ..Default::default() };
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let limits = WikiBudget { max_calls, ..Default::default() };
        let mut input = initial();
        input.push(AgentChatMessage::User("optional ".repeat(200)));
        let mut observed = Vec::new();
        let output = runtime.plan(input, &tools(), limits, |_, _| Ok("evidence ".repeat(200)),
            |_, text| observed.push(text.to_owned()), || Ok("final contract".into()), || Ok(())).unwrap();
        assert_eq!(output.as_deref(), Some("{}"));
        assert_eq!(observed, vec!["evidence ".repeat(200); max_calls.min(2)]);
        assert_eq!(options.stats().finish_reason.as_deref(), Some(reason));
        assert!(options.stats().failure_reason.is_none());
        let sent = server.join().unwrap();
        assert!(sent[1]["tools"].is_null());
        assert_eq!(sent[1]["messages"].as_array().unwrap().len(), 3);
        assert_eq!(sent[1]["messages"][0]["content"], "rules");
        assert_eq!(sent[1]["messages"][1]["content"], "target");
        assert_eq!(sent[1]["messages"][2]["content"], "final contract");
    }
}

#[test]
fn plan_replay_stays_bounded_in_large_windows_without_losing_observed_results() {
    let mut turns = vec![batch(1); 7];
    turns.push(answer("notes"));
    turns.push(answer("{}"));
    let (client, server) = mock(turns);
    let cancelled = AtomicBool::new(false);
    let options = WikiGenerationOptions { context_window_tokens: Some(256_000), ..Default::default() };
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let mut seen = 0;
    // 每轮有新的等长证据，重复结果提前收尾由单独的总览用例覆盖。
    let mut round = 0;
    runtime.plan(initial(), &tools(), WikiBudget::default(), |_, _| {
        round += 1;
        Ok(format!("{round}{}", "code ".repeat(2_000)).chars().take(10_000).collect())
    }, |_, text| { seen += 1; assert_eq!(text.len(), 10_000); }, || Ok("final".into()), || Ok(())).unwrap();
    assert_eq!(seen, 7);
    assert_eq!(options.stats().result_chars, 70_000);
    for request in server.join().unwrap() {
        let messages = request["messages"].as_array().unwrap();
        assert!(request.to_string().len() < PLAN_REPLAY_BYTES + 4096);
        for (i, item) in messages.iter().enumerate() {
            if item["role"] == "tool" { assert_eq!(messages[i - 1]["tool_calls"][0]["id"], item["tool_call_id"]); }
        }
    }
}

#[test]
fn revocation_during_plan_dispatch_stops_observation_and_finalization() {
    let (client, server) = mock(vec![batch(2)]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let options = WikiGenerationOptions { policy: WikiAccessPolicy::new(vec![], cancelled.clone()), ..Default::default() };
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let output = runtime.plan(initial(), &tools(), WikiBudget::default(), |_, _| {
        cancelled.store(true, Ordering::Release);
        Ok("late result".into())
    }, |_, _| panic!(), || panic!(), || Ok(())).unwrap();
    assert!(output.is_none());
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!((options.stats().calls, options.stats().result_chars), (1, 0));
}

#[test]
fn snapshot_is_checked_before_retry_and_before_the_final_plan_request() {
    let cancelled = AtomicBool::new(false);
    for retry in [false, true] {
        let reply = if retry { "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into() } else { answer("notes") };
        let (client, server) = mock(vec![reply]);
        let options = WikiGenerationOptions::default();
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let mut checks = 0;
        let guard = || {
            checks += 1;
            if checks == 1 { Ok(()) } else { Err(GitError::Message("changed".into())) }
        };
        let result = if retry {
            runtime.plain_guarded(initial(), false, true, guard)
        } else {
            runtime.plan(initial(), &tools(), WikiBudget::default(), |_, _| panic!(), |_, _| panic!(), || Ok("final".into()), guard)
        };
        assert!(matches!(result, Err(GitError::Message(text)) if text == "changed"));
        assert_eq!(checks, 2);
        assert_eq!(server.join().unwrap().len(), 1);
        assert_eq!((options.stats().requests, options.stats().retries), (1, 0));
    }
}

#[test]
fn cancellation_during_backoff_prevents_retry_and_later_requests() {
    let (client, server) = mock(vec!["HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into()]);
    let options = WikiGenerationOptions::default();
    let cancelled = AtomicBool::new(false);
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let result = runtime.run(initial(), &tools(), WikiBudget::default(), |event| {
        if matches!(event, WikiAgentEvent::Progress(text) if text.contains("Retry 1/")) {
            cancelled.store(true, Ordering::Release);
        }
    }, |_, _| panic!()).unwrap();
    assert!(result.is_none());
    assert_eq!(server.join().unwrap().len(), 1);
    assert!(runtime.plain(initial(), true, false).unwrap().is_none());
    assert!(runtime.plain(initial(), false, false).unwrap().is_none());
    assert_eq!((options.stats().requests, options.stats().retries), (1, 0));
}

#[test]
fn blocked_redirect_and_revocation_do_not_reissue_wiki_requests() {
    let (client, server) = mock(vec!["HTTP/1.1 307 Temporary Redirect\r\nLocation: /different-service\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into()]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut options = WikiGenerationOptions::default();
    let err = options.request_wiki_text(&client, &initial(), languages(), &cancelled, false).unwrap_err();
    assert!(err.is_message("ai.wiki.redirect_blocked"));
    assert_eq!(server.join().unwrap().len(), 1);
    options.policy = WikiAccessPolicy::new(vec![], cancelled.clone()).with_guard(Arc::new(|| false));
    assert!(options.request_wiki_text(&client, &initial(), languages(), &cancelled, true).unwrap().is_none());
    assert_eq!(options.stats().requests, 1);
}

#[test]
fn cancellation_while_streaming_preserves_split_lines_and_stops_before_tools() {
    let (client, server) = mock(vec![response(json!({"content":"visible\n"}), "stop")]);
    let cancelled = AtomicBool::new(false);
    let options = WikiGenerationOptions::default();
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let mut buffer = WikiDeltaBuffer::default();
    assert!(buffer.push("pass", false).is_none());
    let line = buffer.push("word=hidden_example\n", false).unwrap();
    assert_eq!(line.trim_end(), "password=hidden_example");
    let output = runtime.run(initial(), &tools(), WikiBudget::default(), |event| {
        if let WikiAgentEvent::Delta { content: Some(_), .. } = event {
            cancelled.store(true, Ordering::Release);
        }
    }, |_, _| panic!()).unwrap();
    assert!(output.is_none());
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!(options.stats().calls, 0);
}

fn chapter_read(id: &str, path: &str, line: usize) -> String {
    response(json!({"content":"draft_suggestion\n", "reasoning_content":"private_reasoning", "tool_calls":[{
        "index":0, "id":id, "type":"function", "function":{"name":"read_lines",
            "arguments":json!({"path":path,"start":line,"end":line}).to_string()}
    }]}), "tool_calls")
}

#[test]
fn assessment_hands_real_tool_turns_to_the_current_chapter_without_replaying_the_proposal() {
    let (dir, repo, service) = init_repo();
    let path = "src/tasks.rs";
    write_file(dir.path(), path, "fn from_commit() {}\nfn second_step() {}\n");
    let oid = commit_all(&repo, "tasks").to_string();
    write_file(dir.path(), path, "fn uncommitted() {}\n");
    let graph = crate::wiki::cluster::build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let (_, mut pages) = parse_and_normalize_outline(
        r#"{"pages":[{"slug":"overview"},{"slug":"tasks","title":"Tasks","owned_files":["src/tasks.rs"]}]}"#,
        &repo, &oid, None, &graph, Language::En).unwrap();
    pages[1].summary = "legacy_summary".into();
    let spec = PageSpec { title: "Tasks".into(), roots: vec!["src".into()], summary: "chosen_responsibility".into(),
        evidence: vec![path.into()], ..Default::default() };
    let raw = r#"{"reason":"proposal_only", "items":[], "items":[]}"#;
    for parent in [false, true] {
        let lang = if parent { languages() } else { TaskLanguages { system: Language::En, output: Language::ZhCn } };
        let old_cancel = Arc::new(AtomicBool::new(false));
        let old = WikiGenerationOptions { policy: WikiAccessPolicy::new(spec.roots.clone(), old_cancel.clone()), ..Default::default() };
        let (client, server) = mock(vec![chapter_read("before", path, 1), answer(raw),
            chapter_read("after", path, 2), answer("## Verified")]);
        let mut observed = Vec::new();
        let mut events = Vec::new();
        let result = assess_chapter(&old, dir.path(), &oid, None, None, &spec, 5, &service, &client, lang, &old_cancel,
            |event| events.push(event), |name, content| observed.push((name.to_owned(), content.to_owned())), || Ok(())).unwrap();
        assert_eq!(result.as_deref(), Some(raw));
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].0, "read_lines");
        assert!(observed[0].1.contains("from_commit"));
        assert!(!events.iter().any(|e| matches!(e, WikiAgentEvent::Delta { .. })));
        for marker in ["proposal_only", "draft_suggestion", "private_reasoning", "from_commit"] {
            assert!(!format!("{events:?}").contains(marker));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut options = if parent {
            old_cancel.store(true, Ordering::Release);
            WikiGenerationOptions { usage: old.usage, exploration: old.exploration,
                policy: WikiAccessPolicy::new(spec.roots.clone(), cancelled.clone()),
                chapter_summary: Some("new_parent_duty".into()), ..Default::default() }
        } else { old.clone() };
        options.chapter.is_parent = parent;
        let outcome = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[1], &[], &pages,
            &graph, "", None, &service, &client, "mock", lang, &cancelled, |_| {}).unwrap().unwrap();
        assert_eq!(outcome.page.markdown, "## Verified");
        assert!(options.policy.evidence().contains(&(path.into(), 1, 1)));
        assert!(options.policy.evidence().contains(&(path.into(), 2, 2)));
        let stats = options.stats();
        assert_eq!((stats.rounds, stats.calls, stats.requests, stats.retries), (2, 2, 4, 0));
        let sent = server.join().unwrap();
        let system = sent[0]["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains(lang.output_instruction()) && system.contains(if parent { "维护任务" } else { "maintenance tasks" }));
        let target: Value = serde_json::from_str(sent[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(target["summary"], "chosen_responsibility");
        assert_eq!(target["max_children"], 5);
        assert!(sent[2]["tools"].is_array());
        let messages = sent[2]["messages"].as_array().unwrap();
        let reply = messages.last().unwrap();
        assert_eq!(reply["tool_call_id"], "before");
        assert_eq!(reply["content"], observed[0].1);
        assert_eq!(messages[messages.len() - 2]["tool_calls"][0]["id"], "before");
        let body = sent[2]["messages"].to_string();
        assert!(body.contains(if parent { "父页只写" } else { "Leaf chapters" }));
        assert!(body.contains(if parent { "new_parent_duty" } else { "chosen_responsibility" }));
        for marker in ["proposal_only", "draft_suggestion", "private_reasoning", "max_children", "legacy_summary", "uncommitted"] {
            assert!(!body.contains(marker), "{marker}");
        }
        assert!(sent[3]["messages"].to_string().contains("second_step"));
        // 调用路径仍被允许，但旧搜索范围更大，整组历史不能跨越新任务的边界。
        options.policy = WikiAccessPolicy::new(vec![path.into()], cancelled.clone());
        let narrowed = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[1], &[], &pages,
            &graph, "", None, &service, &client, "mock", lang, &cancelled, |_| panic!());
        assert!(narrowed.is_err_and(|e| e.is_message("ai.wiki.scope")));
        assert!(options.policy.evidence().is_empty());
    }
}

#[test]
fn a_direct_malformed_proposal_is_returned_once_without_inventing_evidence() {
    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "a.rs", "fn a() {}\n");
    let oid = commit_all(&repo, "chapter").to_string();
    let (client, server) = mock(vec![answer("not JSON")]);
    let options = WikiGenerationOptions::default();
    let raw = assess_chapter(&options, dir.path(), &oid, None, None, &PageSpec::default(), 2,
        &service, &client, languages(), &AtomicBool::new(false), |event| assert!(!matches!(event, WikiAgentEvent::Delta { .. })),
        |_, _| panic!(), || Ok(())).unwrap();
    assert_eq!(raw.as_deref(), Some("not JSON"));
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!((options.stats().requests, options.stats().calls, options.stats().retries), (1, 0, 0));
}

#[test]
fn assessment_soft_failures_keep_evidence_and_share_the_remaining_budget() {
    let cancelled = AtomicBool::new(false);
    for last in [answer(""), response(json!({"reasoning_content":"only"}), "stop"), response(json!({"content":"partial"}), "length")] {
        let (client, server) = mock(vec![chapter_read("e", "a.rs", 1), last, answer("# Page")]);
        let mut options = WikiGenerationOptions::default();
        options.preferences.page.max_calls = 1;
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let mut history = WikiPageHistory::default();
        let raw = runtime.assess(initial(), &tools(), &mut history,
            |e| assert!(!matches!(e, WikiAgentEvent::Delta { .. })), |_, _| Ok("verified".into()), |_, _| {}, || Ok(())).unwrap();
        assert_eq!(raw.as_deref(), Some(""));
        runtime.run_page(initial(), &tools(), options.preferences.page, crate::wiki::WikiPageKind::Module,
            history, |_| {}, |_, _| panic!()).unwrap();
        let sent = server.join().unwrap();
        assert!(sent[1]["tools"].is_null() && sent[2]["tools"].is_null());
        assert!(sent[1]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().contains("JSON"));
        let body = sent[2]["messages"].to_string();
        assert!(body.contains("verified") && body.contains("Markdown") && !body.contains("JSON"));
        assert_eq!((options.stats().calls, options.stats().requests, options.stats().retries), (1, 3, 0));
    }
}

#[test]
fn assessment_propagates_revocation_scope_version_and_transport_failures() {
    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "src/a.rs", "fn verified() {}\n");
    let oid = commit_all(&repo, "chapter").to_string();
    let spec = PageSpec { roots: vec!["src".into()], ..Default::default() };
    for (reply, expected) in [
        (chapter_read("blocked", "src/.env", 1), "ai.wiki.scope"),
        (chapter_read("outside", "other/a.rs", 1), "ai.wiki.scope"),
        (response(json!({"content":"filtered"}), "content_filter"), "ai.protocols.98e67532853a"),
        ("HTTP/1.1 307 Temporary Redirect\r\nLocation: /other\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into(), "ai.wiki.redirect_blocked"),
        (answer("unvalidated"), "changed"), (answer("cancelled"), "cancelled"),
    ] {
        let (client, server) = mock(vec![reply]);
        let options = WikiGenerationOptions::default();
        let cancelled = AtomicBool::new(false);
        let mut checks = 0;
        let result = assess_chapter(&options, dir.path(), &oid, None, None, &spec, 3, &service, &client, languages(),
            &cancelled, |_| {}, |_, _| panic!(), || {
                checks += 1;
                if checks == 2 && expected == "changed" { return Err(GitError::Message("changed".into())); }
                if checks == 2 && expected == "cancelled" { cancelled.store(true, Ordering::Release); }
                Ok(())
            });
        match expected {
            "changed" => assert!(matches!(result, Err(GitError::Message(s)) if s == expected)),
            "cancelled" => assert_eq!(result.unwrap(), None),
            _ => assert!(result.unwrap_err().is_message(expected)),
        }
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[test]
fn chapter_rejects_a_bare_or_fenced_assessment_before_preview() {
    assert!(!guard::assessment_json("# Example\n\n```json\n{\"items\":[]}\n```"));
    assert!(!guard::assessment_json(r#"{"items":[{"sku":42}]}"#));
    assert!(!guard::assessment_json(r#"{"items":[],"page":1}"#));
    assert!(guard::assessment_json(r#"{"items":[{"title":"Child","files":["a.rs"]}]}"#));
    for raw in ["{\n\"items\":[]\n}", "```json\n{\"reason\":\"split\",\"items\":[]}\n```"] {
        let (client, server) = mock(vec![answer(raw)]);
        let options = WikiGenerationOptions::default();
        let cancelled = AtomicBool::new(false);
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let result = runtime.run_page(initial(), &tools(), options.preferences.page, crate::wiki::WikiPageKind::Module,
            Default::default(), |e| assert!(!matches!(e, WikiAgentEvent::Delta { .. })), |_, _| panic!());
        assert!(result.unwrap_err().is_message("ai.wiki.assessment_instead_of_page"));
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[test]
fn assessment_cache_keeps_complete_signed_pairs_and_discards_oversized_turns() {
    let signature = json!({"type":"thinking","thinking":"opaque","signature":"signed"});
    let call = json!({"type":"tool_use","id":"call","name":"read_lines","input":{}});
    let mut saved = WikiPageHistory::default();
    let make_round = |signed: Value| vec![
        AgentChatMessage::AssistantOpaque { content: "proposal".into(),
            tool_calls: vec![AgentToolCall { id:"call".into(), name:"read_lines".into(), arguments:"{}".into() }],
            history: AgentProtocolHistory::AnthropicMessages(vec![signed, json!({"type":"text","text":"proposal"}), call.clone()]) },
        AgentChatMessage::Tool { tool_call_id: "call".into(), content: "result".into() },
        AgentChatMessage::User("assessment only".into()),
    ];
    saved.capture(make_round(signature.clone()), 2);
    assert_eq!(saved.messages.len(), 2);
    let AgentChatMessage::AssistantOpaque { content, history: AgentProtocolHistory::AnthropicMessages(blocks), .. } = &saved.messages[0]
        else { panic!() };
    assert!(content.is_empty());
    assert_eq!(blocks, &vec![signature, call.clone()]);
    let mut large = WikiPageHistory::default();
    large.capture(make_round(json!({"type":"redacted_thinking","data":"x".repeat(PLAN_REPLAY_BYTES)})), 3);
    assert!(large.messages.is_empty());
}

#[test]
fn overview_explains_workflows_and_uses_the_configured_document_budget_in_both_languages() {
    let mut prefs = WikiAiPreferences::default();
    prefs.page = WikiBudget { max_rounds: 17, max_calls: 36, max_result_chars: 9_000, max_total_result_chars: 80_000 };
    for system in [Language::En, Language::ZhCn] {
        let lang = TaskLanguages { system, output: Language::ZhCn };
        let prompt = wiki_system_prompt(&prefs, "overview", lang, "architecture", true);
        for unwanted in ["300 字", "150 English words", "最多三段", "three short paragraphs", "klado-wiki://"] {
            assert!(!prompt.contains(unwanted), "{unwanted}");
        }
        assert!(prompt.contains("klado-src://") && prompt.contains(lang.output_instruction()));
        assert!(prompt.contains("##") && prompt.contains(if system == Language::En { "workflow" } else { "核心流程" }));
        assert!(prompt.contains(if system == Language::En { "17 rounds, 36 calls" } else { "17 轮、36 次调用" }));
    }
}

#[test]
fn overview_prose_gets_one_structural_revision_with_tools_unless_customized() {
    let prose = "这是桌面应用。\n\n从 `[main](klado-src://src/main.rs#L1)` 开始。\n\n继续阅读界面和服务。";
    for custom in [false, true] {
        let mut options = WikiGenerationOptions::default();
        let mut responses = vec![answer(prose)];
        if custom {
            options.preferences.prompts.insert("overview".into(), WikiPrompt::Replace("自由行文".into()));
        } else {
            responses.extend([batch(1), answer("Revised prose.")]);
        }
        let (client, server) = mock(responses);
        let cancelled = AtomicBool::new(false);
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let result = runtime.run_page(initial(), &tools(), options.preferences.page, crate::wiki::WikiPageKind::Overview, Default::default(),
            |_| {}, |_, _| Ok("source proof".into())).unwrap().unwrap();
        let sent = server.join().unwrap();
        if custom {
            assert_eq!(sent.len(), 1);
            assert_eq!(result, prose);
        } else {
            assert_eq!(sent.len(), 3);
            assert!(sent[1]["tools"].is_array());
            assert_eq!(sent[1]["messages"][2]["content"], prose);
            assert!(sent[1]["messages"][3]["content"].as_str().unwrap().contains("##"));
            assert!(sent[2]["messages"].to_string().contains("source proof"));
            assert_eq!(result, "Revised prose.");
            assert_eq!(options.stats().calls, 1);
        }
    }
}

#[test]
fn overview_can_follow_a_real_flow_past_five_rounds_and_ten_calls() {
    let (dir, repo, service) = init_repo();
    let mut turns = Vec::new();
    for n in 0..6 {
        let mut calls = Vec::new();
        for i in 0..2 {
            let path = format!("src/step{n}_{i}.rs");
            write_file(dir.path(), &path, &format!("fn step{n}_{i}() {{}}\n"));
            calls.push(json!({"index":i,"id":format!("id_{n}_{i}"),"type":"function","function":{
                "name":"read_lines","arguments":json!({"path":path,"start":1,"end":1}).to_string()}}));
        }
        turns.push(response(json!({"tool_calls":calls}), "tool_calls"));
    }
    let oid = commit_all(&repo, "flow").to_string();
    let graph = crate::wiki::cluster::build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let (_, pages) = parse_and_normalize_outline(r#"{"pages":[{"kind":"overview"}]}"#,
        &repo, &oid, None, &graph, Language::En).unwrap();
    turns.push(answer("## Architecture\n\n[Start](klado-src://src/step0_0.rs#L1)\n\n## Workflow\n\n[End](klado-src://src/step5_1.rs#L1)"));
    turns.push(answer("Terms"));
    let (client, server) = mock(turns);
    let options = WikiGenerationOptions::default();
    let result = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[0], &[], &pages,
        &graph, "", None, &service, &client, "mock", languages(), &AtomicBool::new(false), |_| {}).unwrap().unwrap();
    assert_eq!(result.page.verified_citations.len(), 2);
    let sent = server.join().unwrap();
    assert!(sent[6]["tools"].is_array() && sent[7]["tools"].is_null());
    let stats = options.stats();
    assert_eq!((stats.rounds, stats.calls, stats.finish_reason), (6, 12, None));
}

#[test]
fn overview_rewrites_once_on_length_with_evidence_and_no_more_tools() {
    for forced_finish in [false, true] {
        let (client, server) = mock_with_limit(vec![batch(1), response(json!({"content":"partial draft\n"}), "length"), answer("Short guide")], 4000);
        let cancelled = AtomicBool::new(false);
        let options = WikiGenerationOptions::default();
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let mut limits = options.preferences.page;
        if forced_finish { limits.max_rounds = 1; }
        let mut preview = String::new();
        let result = runtime.run_page(initial(), &tools(), limits, crate::wiki::WikiPageKind::Overview, Default::default(), |event| match event {
            WikiAgentEvent::RequestStarted => preview.clear(),
            WikiAgentEvent::Delta { content: Some(text), .. } => preview.push_str(&text),
            _ => {}
        }, |_, _| Ok("entry evidence".into())).unwrap();
        assert_eq!(result.as_deref(), Some("Short guide"));
        assert_eq!(preview, "Short guide");
        let stats = options.stats();
        assert_eq!((stats.calls, stats.requests, stats.retries), (1, 3, 1));
        assert_eq!(stats.finish_reason.as_deref(), Some("output_limit"));
        assert!(stats.failure_reason.is_none());
        let sent = server.join().unwrap();
        assert_eq!(sent[1]["tools"].is_null(), forced_finish);
        assert!(sent[2]["tools"].is_null());
        assert_eq!(sent[2]["max_tokens"], 4000);
        let messages = sent[2]["messages"].to_string();
        assert!(messages.contains("entry evidence") && messages.contains("分节标题") && messages.contains("源码链接"));
        assert!(!messages.contains("三句话"));
        assert!(!messages.contains("partial draft") && !messages.contains("工具查询结束"));
    }
}

#[test]
fn chapter_length_retry_keeps_the_page_boundary_and_never_restarts_exploration() {
    for parent in [false, true] {
        let mut options = WikiGenerationOptions::default();
        options.chapter.is_parent = parent;
        let (client, server) = mock(vec![batch(1), response(json!({"content":"UNFINISHED"}), "length"), answer("## Verified")]);
        let cancelled = AtomicBool::new(false);
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let result = runtime.run_page(initial(), &tools(), WikiBudget { max_rounds: 1, ..options.preferences.page },
            crate::wiki::WikiPageKind::Module, Default::default(), |_| {}, |_, _| Ok("local evidence".into())).unwrap();
        assert_eq!(result.as_deref(), Some("## Verified"));
        let sent = server.join().unwrap();
        assert!(sent[1]["tools"].is_null() && sent[2]["tools"].is_null());
        assert_eq!(sent[1]["messages"].as_array().unwrap().len(), sent[2]["messages"].as_array().unwrap().len());
        let last = sent[2]["messages"].to_string();
        assert!(!last.contains("UNFINISHED") && last.contains("local evidence"));
        assert!(last.contains(if parent { "子章节" } else { "本功能" }));
        assert_eq!((options.stats().calls, options.stats().retries), (1, 1));
    }
}

#[test]
fn overview_second_cutoff_fails_and_cancellation_stops_the_rewrite() {
    for cancel in [false, true] {
        let (client, server) = mock(vec![response(json!({"content":"partial\n"}), "length"); if cancel { 1 } else { 2 }]);
        let cancelled = AtomicBool::new(false);
        let options = WikiGenerationOptions::default();
        let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
        let result = runtime.run_page(initial(), &tools(), options.preferences.page, crate::wiki::WikiPageKind::Overview, Default::default(),
            |event| if cancel && matches!(event, WikiAgentEvent::RequestStarted) && options.stats().requests == 1 {
                cancelled.store(true, Ordering::Release);
            },
            |_, _| panic!());
        let sent = server.join().unwrap();
        if cancel {
            assert_eq!(result.unwrap(), None);
            assert_eq!(options.stats().requests, 1);
        } else {
            assert!(result.unwrap_err().is_message(crate::ai::client::AgentStreamError::OUTPUT_LIMIT_KEY));
            assert_eq!(options.stats().failure_reason.as_deref(), Some("output_limit"));
            assert_eq!(options.stats().retries, 1);
            assert!(sent[0]["tools"].is_array() && sent[1]["tools"].is_null());
        }
    }
}

#[test]
fn overview_reads_actual_manifest_and_finishes_after_two_repeated_rounds() {
    let (dir, repo, service) = init_repo();
    let manifest = "[package]\nname = \"example-app\"\nversion = \"3.2.1\"\n";
    write_file(dir.path(), "Cargo.toml", manifest);
    write_file(dir.path(), "src/main.rs", "fn main() {}\n");
    let oid = commit_all(&repo, "overview").to_string();
    let graph = crate::wiki::cluster::build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let (_, pages) = parse_and_normalize_outline(r#"{"pages":[{"kind":"overview"}]}"#,
        &repo, &oid, None, &graph, Language::En).unwrap();
    let read = |id, end| response(json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{
        "name":"read_lines","arguments":json!({"path":"Cargo.toml","start":1,"end":end}).to_string()}}]}), "tool_calls");
    let (client, server) = mock(vec![read("a", 30), read("b", 60), read("c", 30), answer("# Project overview\n\nThe project handles token refresh."), answer("Terms")]);
    let options = WikiGenerationOptions::default();
    let page = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[0], &[], &pages,
        &graph, "", None, &service, &client, "mock", languages(), &AtomicBool::new(false), |_| {}).unwrap().unwrap().page;
    assert!(page.markdown.contains("token refresh"));
    let sent = server.join().unwrap();
    let tool = sent[1]["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool").unwrap();
    let data: Value = serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
    assert_eq!(data["results"][1]["line"], "name = \"example-app\"");
    assert_eq!(data["results"][2]["line"], "version = \"3.2.1\"");
    assert!(sent[2]["tools"].is_array() && sent[3]["tools"].is_null());
    assert!(sent[3]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().contains("连续两轮"));
    let stats = options.stats();
    assert_eq!((stats.calls, stats.rounds, stats.repeated_rounds), (3, 3, 2));
    assert_eq!(stats.finish_reason.as_deref(), Some("repeated_results"));
}

#[test]
fn provider_loop_notice_is_not_a_document_even_with_normal_finish() {
    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "src/main.rs", "fn main() {}\n");
    let oid = commit_all(&repo, "notice").to_string();
    let graph = crate::wiki::cluster::build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let (_, pages) = parse_and_normalize_outline(r#"{"pages":[{"kind":"overview"}]}"#,
        &repo, &oid, None, &graph, Language::En).unwrap();
    let notice = "这一轮在发给模型之前已被停止：Agent 连续 9 次调用了同一个工具，每次得到的结果都一样（read_lines）。模型陷入了重复。";
    assert!(!guard::provider_stop(&format!("# 工具循环保护\n\n{notice}")));
    assert!(guard::provider_stop("This turn was stopped before reaching the model. The same tool gave the same result."));
    let (client, server) = mock(vec![answer(notice)]);
    let options = WikiGenerationOptions::default();
    let result = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[0], &[], &pages,
        &graph, "", None, &service, &client, "mock", languages(), &AtomicBool::new(false), |_| {});
    assert!(result.is_err_and(|err| err.is_message(guard::PROVIDER_STOP.key)));
    assert_eq!(options.stats().failure_reason.as_deref(), Some("provider_loop"));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn a_failed_glossary_does_not_discard_verified_overview() {
    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "src/main.rs", "fn main() {}\n");
    let oid = commit_all(&repo, "overview").to_string();
    let graph = crate::wiki::cluster::build_directory_fallback_graph(&repo, &oid, None).unwrap();
    let (_, pages) = parse_and_normalize_outline(r#"{"pages":[{"kind":"overview"}]}"#,
        &repo, &oid, None, &graph, Language::En).unwrap();
    let (client, server) = mock(vec![answer("# Overview"), response(json!({"content":"partial"}), "length")]);
    let cancelled = AtomicBool::new(false);
    let options = WikiGenerationOptions::default();
    let generated = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[0], &[], &pages,
        &graph, "", None, &service, &client, "mock", languages(), &cancelled, |_| {}).unwrap().unwrap();
    assert_eq!(generated.page.markdown, "# Overview");
    assert!(generated.glossary_summary.is_none());
    let sent = server.join().unwrap();
    assert!(sent[1]["tools"].is_null());
    assert_eq!(options.stats().requests, 2);
    assert_eq!(options.stats().rounds, 0);
}

#[test]
fn restricted_page_omits_legacy_inputs_and_outline_zero_disables_correction() {
    let (dir, repo, service) = init_repo();
    write_file(dir.path(), "web/main.rs", "fn main() {}\n");
    write_file(dir.path(), "backend/main.rs", "fn blocked_marker() {}\n");
    let oid = commit_all(&repo, "wiki").to_string();
    let mut graph = crate::wiki::cluster::build_directory_fallback_graph(&repo, &oid, None).unwrap();
    graph.coverage_summary = "blocked_marker".into();
    for cluster in &mut graph.clusters { cluster.coverage_note = "blocked_marker".into(); }
    let (_, mut pages) = parse_and_normalize_outline(
        r#"{"pages":[{"slug":"overview","title":"blocked_marker"},{"slug":"web","title":"Web","owned_files":["web/main.rs"]}]}"#,
        &repo, &oid, None, &graph, Language::En,
    ).unwrap();
    pages[1].markdown = "blocked_marker".into();
    pages[1].focus_symbols.push("blocked_marker".into());
    let cancelled = Arc::new(AtomicBool::new(false));
    let options = WikiGenerationOptions {
        policy: WikiAccessPolicy::new(vec!["web".into()], cancelled.clone()),
        preferences: WikiAiPreferences { outline_retries: 0, ..Default::default() },
        ..Default::default()
    };
    let (client, server) = mock(vec![answer("# Web"), answer("bad JSON")]);
    let generated = generate_wiki_page_with_options(&options, dir.path(), &oid, None, None, &pages[1], &[], &pages,
        &graph, "blocked_marker", Some(&oid), &service, &client, "mock", languages(), &cancelled, |_| {}).unwrap().unwrap();
    assert_eq!(generated.page.markdown, "# Web");
    assert!(plan_wiki_outline_with_options(&options, dir.path(), &oid, None, &graph, &client, languages(), &cancelled).is_err());
    let sent = server.join().unwrap();
    assert_eq!(options.stats().requests, 2);
    assert!(sent[0]["messages"].to_string().contains("web/main.rs"));
    for request in sent {
        let body = request.to_string();
        assert!(!body.contains("blocked_marker") && !body.contains("backend/main.rs"));
    }
}

// 复现 12 轮、83 次调用且只剩一个字符的总览请求。累计用量与单次重放大小必须分开。
#[test]
fn near_character_limit_finishes_once_without_replaying_the_whole_repository() {
    let mut turns = vec![batch(7); 11];
    turns.push(batch(6));
    turns.push(answer("# Verified overview"));
    let (client, server) = mock(turns);
    let cancelled = AtomicBool::new(false);
    let options = WikiGenerationOptions::default();
    let runtime = WikiLoop { options: &options, client: &client, languages: languages(), cancelled: &cancelled };
    let mut calls = 0;
    let mut progress = Vec::new();
    let result = runtime.run(initial(), &tools(), WikiBudget::default(), |event| {
        if let WikiAgentEvent::Progress(s) = event { progress.push(s); }
    }, |_, _| {
        calls += 1;
        let size = if calls == 83 { 6399 } else { 4800 };
        let mut data = format!("evidence {calls} ");
        data.push_str(&"code line ".repeat(640));
        data.truncate(size);
        Ok(data)
    }).unwrap();
    assert_eq!(result.as_deref(), Some("# Verified overview"));
    let stats = options.stats();
    assert_eq!((stats.rounds, stats.calls, stats.result_chars, stats.requests), (12, 83, 399_999, 13));
    assert_eq!(stats.finish_reason.as_deref(), Some("result_chars"));
    let sent = server.join().unwrap();
    assert_eq!(sent.len(), 13);
    for (i, body) in sent.iter().enumerate() {
        assert_eq!(body["tools"].is_null(), i == 12);
        let history = body["messages"].as_array().unwrap();
        assert_eq!(history[0]["content"], "rules");
        assert_eq!(history[1]["content"], "target");
        let mut ids = std::collections::VecDeque::new();
        for msg in history {
            if let Some(calls) = msg["tool_calls"].as_array() {
                assert!(ids.is_empty());
                ids.extend(calls.iter().map(|call| &call["id"]));
            } else if msg["role"] == "tool" {
                assert_eq!(ids.pop_front(), Some(&msg["tool_call_id"]));
            }
        }
        assert!(ids.is_empty());
        assert!(body.to_string().len() < 150_000, "oversized request {}: {} bytes", i + 1, body.to_string().len());
    }
    assert!(sent[12]["messages"].to_string().contains("evidence 83"));
    let phase = progress.last().unwrap();
    let en = crate::ui_i18n::resolve_in(Language::En, phase);
    let zh = crate::ui_i18n::resolve_in(Language::ZhCn, phase);
    assert!(en.contains("Finishing") && en.contains("Request 13") && en.contains("399999"), "{en}");
    assert!(zh.contains("正在收尾") && zh.contains("第 13 次请求") && zh.contains("399999"), "{zh}");
    for phase in progress {
        assert!(!crate::ui_i18n::resolve_in(Language::En, &phase).to_lowercase().contains("waiting"));
        assert!(!crate::ui_i18n::resolve_in(Language::ZhCn, &phase).contains("等待"));
    }
}
