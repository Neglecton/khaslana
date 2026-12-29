//! 排除只比较请求中的主机。不要在这里解析 DNS，尤其不能提前解析 SOCKS5H 的目标。
use std::{collections::HashSet, net::IpAddr};

use ipnet::IpNet;
use url::Host;

use super::{NetworkProxySettings, RECOMMENDED_EXCLUSIONS, messages};
use crate::types::{GitError, Result};
use crate::ui_i18n::LocalizedMessage;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Rule {
    Address(IpAddr),
    Network(IpNet),
    Name(String),
    Subdomains(String),
}

fn address(host: &str) -> Option<IpAddr> {
    if let Some(v6) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return v6.parse().ok().map(IpAddr::V6);
    }
    host.parse().ok()
}

fn domain(host: &str) -> Option<String> {
    if host.contains('%') {
        return None;
    }
    let Host::Domain(name) = Host::parse(host).ok()? else { return None };
    let name = name.strip_suffix('.').unwrap_or(&name);
    if name.is_empty() || name.len() > 253 || name.split('.').any(|label| {
        label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }) {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

impl Rule {
    fn parse(value: &str) -> Option<Self> {
        if let Some((host, bits)) = value.split_once('/') {
            if !bits.bytes().all(|b| b.is_ascii_digit()) { return None; }
            let net = IpNet::new(address(host)?, bits.parse().ok()?).ok()?;
            return Some(Self::Network(net.trunc()));
        }
        if let Some(ip) = address(value) {
            return Some(Self::Address(ip));
        }
        if let Some(suffix) = value.strip_prefix("*.") {
            return domain(suffix).map(Self::Subdomains);
        }
        domain(value).map(Self::Name)
    }

    pub(super) fn text(&self) -> String {
        match self {
            Self::Address(ip) => ip.to_string(),
            Self::Network(net) => net.to_string(),
            Self::Name(name) => name.clone(),
            Self::Subdomains(name) => format!("*.{name}"),
        }
    }
}

pub(super) fn parse(rules: &str) -> Result<Vec<Rule>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (index, line) in rules.lines().enumerate() {
        for text in line.split([',', '，']).map(str::trim).filter(|s| !s.is_empty()) {
            let rule = Rule::parse(text).ok_or_else(|| GitError::Localized(LocalizedMessage::new(
                messages::INVALID_PROXY_EXCLUSION, &[("line", &(index + 1).to_string())],
            )))?;
            if seen.insert(rule.clone()) {
                result.push(rule);
            }
        }
    }
    Ok(result)
}

pub(super) fn matching_rule(rules: &[Rule], host: &str) -> Option<String> {
    if rules.is_empty() { return None; }
    let host = host.trim();
    let found = if let Some(ip) = address(host) {
        rules.iter().find(|rule| match rule {
            Rule::Address(value) => *value == ip,
            Rule::Network(net) => net.contains(&ip),
            _ => false,
        })
    } else {
        let name = domain(host)?;
        rules.iter().find(|rule| match rule {
            Rule::Name(value) => *value == name,
            Rule::Subdomains(suffix) => name.strip_suffix(suffix).is_some_and(|s| s.ends_with('.')),
            _ => false,
        })
    };
    found.map(Rule::text)
}

impl NetworkProxySettings {
    pub fn exclusion_rules(&self) -> Result<Vec<String>> {
        Ok(parse(&self.exclusions)?.iter().map(Rule::text).collect())
    }

    pub fn exclusion_for_host(&self, host: &str) -> Result<Option<String>> {
        Ok(matching_rule(&parse(&self.exclusions)?, host))
    }

    /// 仅补缺项，保留用户原有的文字、顺序和无效行，方便继续编辑。
    pub fn with_recommended_exclusions(current: &str) -> String {
        let mut seen = HashSet::new();
        let mut lines = Vec::new();
        for line in current.lines().chain(RECOMMENDED_EXCLUSIONS.lines()) {
            let entries = line.split([',', '，']).map(str::trim).filter(|s| !s.is_empty())
                .filter(|s| Rule::parse(s).is_none_or(|rule| seen.insert(rule)))
                .collect::<Vec<_>>();
            if !entries.is_empty() {
                lines.push(entries.join(", "));
            }
        }
        lines.join("\n")
    }
}
