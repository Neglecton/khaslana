//! 显式结构化查询按节点或键路径匹配并定位原文件行号。普通读取不依赖解析成功。

use std::collections::BTreeSet;

use quick_xml::{Reader, escape::unescape, events::Event};
use serde_json::{Value, json};

use super::query::{Page, Snapshot};
use crate::types::Result;

struct Row {
    start: usize,
    end: usize,
    data: Value,
}

pub(super) fn query(view: &Snapshot<'_>, page: &mut Page, path: &str, raw: &str, name: &str) -> Result<()> {
    let xml = name == "query_xml";
    let result = if xml { xml_rows(view, raw) } else { json_rows(view, raw) };
    view.check()?;
    let rows = match result {
        Ok(rows) => rows,
        Err(reason) => { page.gap(reason); return Ok(()); }
    };
    let args = page.args.clone();
    let key_path = args["key_path"].as_str().map(|s| s.trim_start_matches("$.").replace('[', ".").replace(']', ""));
    for row in rows {
        let data = &row.data;
        if xml {
            if args["node"].as_str().is_some_and(|node| data["node"] != node) { continue; }
            if let Some(key) = args["attribute"].as_str() {
                let Some(value) = data["attributes"][key].as_str() else { continue };
                if args["value"].as_str().is_some_and(|v| v != value) { continue; }
            } else if let Some(value) = args["value"].as_str()
                && !data["attributes"].as_object().is_some_and(|items| items.values().any(|v| v == value)) { continue; }
        } else if let Some(wanted) = &key_path {
            let keys = data["key_path"].as_str().unwrap_or_default();
            if keys.split('.').count() != wanted.split('.').count() || !keys.split('.').zip(wanted.split('.')).all(|(a, b)| a == b || b == "*") { continue; }
        }
        if args["query"].as_str().is_some_and(|q| !data.to_string().contains(q)) { continue; }
        page.hit(path, row.start, row.end, row.data);
        if page.full() { break; }
    }
    Ok(())
}

type Parsed = std::result::Result<Vec<Row>, &'static str>;

fn xml_rows(view: &Snapshot<'_>, raw: &str) -> Parsed {
    let mut reader = Reader::from_str(raw);
    let mut rows = Vec::new();
    let mut line = 1;
    let mut stack = Vec::<String>::new();
    let mut roots = 0;
    let mut next_check = 0;
    let mut text = String::new();
    let mut text_start = 1;
    loop {
        let pos = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|_| "unsupported_xml")?;
        let start = line;
        let end = reader.buffer_position() as usize;
        line += raw.as_bytes()[pos..end].iter().filter(|b| **b == b'\n').count();
        if rows.len() >= 10_000 || stack.len() > 64 { return Err("structure_limit"); }
        if pos >= next_check {
            view.check().map_err(|_| "cancelled")?;
            next_check = pos + 16 * 1024;
        }
        // 合并同一文本中的字符引用和 CDATA，不加载 DTD、外部实体或链接目标。
        if text.is_empty() { text_start = start; }
        match event {
            Event::Text(t) => {
                text.push_str(std::str::from_utf8(t.as_ref()).map_err(|_| "unsupported_xml")?);
                continue;
            }
            Event::CData(t) => {
                text.push_str(std::str::from_utf8(t.as_ref()).map_err(|_| "unsupported_xml")?);
                continue;
            }
            Event::GeneralRef(_) => {
                text.push_str(&unescape(&raw[pos..end]).map_err(|_| "external_or_entity_denied")?);
                continue;
            }
            _ => {}
        }
        if !text.trim().is_empty() {
            let key = stack.last().ok_or("unsupported_xml")?;
            rows.push(Row { start:text_start, end:start, data:json!({"node":key, "text":text}) });
        }
        text.clear();
        let open = matches!(event, Event::Start(_));
        match event {
            Event::Eof => break,
            Event::DocType(_) => return Err("external_or_entity_denied"),
            Event::Start(tag) | Event::Empty(tag) => {
                if stack.is_empty() { roots += 1; }
                let key = String::from_utf8(tag.name().as_ref().to_owned()).map_err(|_| "unsupported_xml")?;
                if key.len() > 4096 { return Err("structure_limit"); }
                let mut attrs = json!({});
                for attr in tag.attributes() {
                    let attr = attr.map_err(|_| "unsupported_xml")?;
                    let k = std::str::from_utf8(attr.key.as_ref()).map_err(|_| "unsupported_xml")?;
                    let v = std::str::from_utf8(&attr.value).map_err(|_| "unsupported_xml")?;
                    attrs[k] = json!(unescape(v).map_err(|_| "external_or_entity_denied")?);
                }
                rows.push(Row { start, end:line, data:json!({"node":key, "attributes":attrs}) });
                if open { stack.push(key); }
            }
            Event::End(_) => { stack.pop().ok_or("unsupported_xml")?; }
            _ => {}
        }
    }
    if roots != 1 || !stack.is_empty() { return Err("unsupported_xml"); }
    Ok(rows)
}

// 先用标准解析器严格校验，再按原始 token 顺序定位，不能对序列化后的 JSON 猜测行号。
// 不支持的方言、重复键或超深结构整份降级，不能发送此前已解析的半份结果。
fn json_rows(view: &Snapshot<'_>, raw: &str) -> Parsed {
    if serde_json::from_str::<serde::de::IgnoredAny>(raw).is_err() { return Err("unsupported_json"); }
    let mut input = JsonInput { view, raw, line:1, path:Vec::new(), rows:Vec::new(), checked_at:raw.len() };
    input.visit()?;
    Ok(input.rows)
}

struct JsonInput<'a> {
    view: &'a Snapshot<'a>,
    raw: &'a str,
    checked_at: usize,
    line: usize,
    path: Vec<String>,
    rows: Vec<Row>,
}

impl JsonInput<'_> {
    fn next(&mut self) -> Option<u8> {
        let rest = self.raw.trim_start_matches([' ', '\t', '\r', '\n']);
        self.line += self.raw.as_bytes()[..self.raw.len()-rest.len()].iter().filter(|b| **b == b'\n').count();
        self.raw = rest;
        rest.as_bytes().first().copied()
    }

    fn scalar(&mut self) -> std::result::Result<Value, &'static str> {
        let mut iter = serde_json::Deserializer::from_str(self.raw).into_iter::<Value>();
        let value = iter.next().and_then(|v| v.ok()).ok_or("unsupported_json")?;
        self.raw = &self.raw[iter.byte_offset()..];
        Ok(value)
    }

    fn visit(&mut self) -> std::result::Result<(), &'static str> {
        if self.path.len() > 48 || self.rows.len() >= 10_000 { return Err("structure_limit"); }
        if self.checked_at - self.raw.len() >= 16 * 1024 {
            self.view.check().map_err(|_| "cancelled")?;
            self.checked_at = self.raw.len();
        }
        let token = self.next().ok_or("unsupported_json")?;
        if token == b'{' || token == b'[' {
            self.raw = &self.raw[1..];
            let mut seen = BTreeSet::new();
            let mut index = 0;
            while !matches!(self.next(), Some(b'}' | b']')) {
                let name = if token == b'{' {
                    let name = self.scalar()?.as_str().ok_or("unsupported_json")?.to_owned();
                    if !seen.insert(name.clone()) || self.next() != Some(b':') { return Err("unsupported_json"); }
                    self.raw = &self.raw[1..];
                    name
                } else { index.to_string() };
                self.path.push(name);
                self.visit()?;
                self.path.pop();
                index += 1;
                if self.next() == Some(b',') { self.raw = &self.raw[1..]; }
            }
            self.raw = &self.raw[1..];
        } else {
            let value = self.scalar()?;
            // 同一父键会出现在每条子记录中，限制展开后的路径长度，避免长键成倍占用内存。
            let key_path = self.path.join(".");
            if key_path.len() > 4096 { return Err("structure_limit"); }
            let data = json!({"key_path":key_path, "mapping":value});
            self.rows.push(Row { start:self.line, end:self.line, data });
        }
        Ok(())
    }
}
