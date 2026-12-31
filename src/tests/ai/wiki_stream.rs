use super::*;
use crate::language::Language;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

const SSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
const LIMIT: Duration = Duration::from_secs(4);

fn read_request(socket: &TcpStream, method: &str) {
    let mut reader = BufReader::new(socket);
    let mut lines = reader.by_ref().lines();
    assert!(lines.next().unwrap().unwrap().starts_with(method));
    let mut length = 0;
    for line in lines {
        let line = line.unwrap();
        if line.is_empty() { break; }
        if let Some((key, value)) = line.split_once(':') && key.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        }
    }
    reader.read_exact(&mut vec![0; length]).unwrap();
}

// 模拟代理时，在同一回环连接上先应答 CONNECT，再扮演模型服务，不向其他地址转发。
fn loopback(
    proxy: bool, cancel: Option<Arc<AtomicBool>>, serve: impl FnOnce(&mut TcpStream) + Send + 'static,
) -> Result<AgentTurn, AgentStreamError> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let client = ChatClient::new(AiProviderSettings {
        base_url: base_url.clone(), model: "mock".into(), api_type: AiApiType::ChatCompletions,
        request_timeout_secs: if cancel.is_some() { 15 } else { 1 }, ..Default::default()
    }, proxy.then_some(base_url));
    let server = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + LIMIT;
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(LIMIT)).unwrap();
        if proxy {
            read_request(&socket, "CONNECT ");
            socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").unwrap();
        }
        read_request(&socket, "POST ");
        serve(&mut socket);
    });
    let start = Instant::now();
    let messages = [AgentChatMessage::User("fixture".into())];
    let result = if let Some(cancel) = cancel {
        let mut sent = 0;
        let result = client.request_wiki_stream_counted(&messages, &[], 128, &mut |_| {}, &|| false,
            &mut || sent += 1, Some(cancel));
        assert_eq!(sent, 1);
        result
    } else {
        client.request_wiki_stream_until(&messages, &[], 128, &mut |_| {}, &|| false)
    };
    let elapsed = start.elapsed();
    server.join().unwrap();
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    result
}

fn wait_for_disconnect(socket: &mut TcpStream) {
    match socket.read(&mut [0]) {
        Ok(0) => {}
        Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => {}
        other => panic!("{other:?}"),
    }
}

fn assert_timeout(error: AgentStreamError) {
    assert!(!error.retryable());
    assert_eq!(error.retry_ceiling(), 0);
    assert!(error.display_in(Language::ZhCn).contains("超时"));
    assert!(error.display_in(Language::En).contains("timed out"));
}

#[test]
fn wiki_no_response_headers_times_out() {
    assert_timeout(loopback(false, None, wait_for_disconnect).unwrap_err());
}

fn stall(socket: &mut TcpStream, fragment: &[u8]) {
    socket.write_all(SSE).unwrap();
    let start = Instant::now();
    while start.elapsed() < LIMIT && socket.write_all(fragment).is_ok() {
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn wiki_proxy_heartbeats_and_empty_deltas_do_not_extend_deadline() {
    assert_timeout(loopback(true, None, |socket| {
        stall(socket, b": keepalive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}\n\n");
    }).unwrap_err());
}

#[test]
fn wiki_bytes_without_newline_do_not_extend_deadline() {
    assert_timeout(loopback(false, None, |socket| stall(socket, b"x")).unwrap_err());
}

#[test]
fn wiki_continuous_text_reasoning_and_tool_arguments_can_outlast_timeout() {
    let start = Instant::now();
    let turn = loopback(false, None, |socket| {
        socket.write_all(SSE).unwrap();
        for delta in [
            json!({"content":"ok"}), json!({"reasoning_content":"thinking"}),
            json!({"tool_calls":[{"id":"1","function":{"name":"read","arguments":"{"}}]}),
            json!({"tool_calls":[{"function":{"arguments":"\"line\":"}}]}),
            json!({"tool_calls":[{"function":{"arguments":"1}"}}]}),
        ] {
            write!(socket, "data: {}\n\n", json!({"choices":[{"delta":delta}]})).unwrap();
            thread::sleep(Duration::from_millis(350));
        }
        socket.write_all(b"data: [DONE]\n\n").unwrap();
    }).unwrap();
    assert!(start.elapsed() > Duration::from_secs(1));
    assert_eq!(turn.content, "ok");
    assert_eq!(turn.reasoning.as_deref(), Some("thinking"));
    assert_eq!(turn.tool_calls[0].arguments, r#"{"line":1}"#);
}

#[test]
fn wiki_cancel_does_not_wait_for_a_silent_peer_to_close() {
    // 不读客户端的 FIN，也不主动断开，确保取消不依赖对端配合关闭。
    let flag = Arc::new(AtomicBool::new(false));
    let result = loopback(false, Some(flag.clone()), move |_| {
        thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::Release);
        thread::sleep(Duration::from_secs(3));
    });
    let error = result.unwrap_err();
    assert!(!error.retryable());
    assert!(error.display_in(Language::En).contains("cancelled"));
}

#[test]
fn wiki_cancel_interrupts_blocked_headers_and_incomplete_line() {
    for proxy in [false, true] {
        let flag = Arc::new(AtomicBool::new(false));
        let error = loopback(proxy, Some(flag.clone()), move |socket| {
            if proxy {
                socket.write_all(SSE).unwrap();
                socket.write_all(b"data: {").unwrap();
            }
            thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::Release);
            wait_for_disconnect(socket);
        }).unwrap_err();
        assert!(!error.retryable());
        assert_eq!(error.retry_ceiling(), 0);
        assert!(error.display_in(Language::ZhCn).contains("取消"));
        assert!(error.display_in(Language::En).contains("cancelled"));
    }
}
