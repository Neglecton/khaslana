use khaslana::types::domain_ui_resources;
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use directories::UserDirs;
use gpui::{Context, IntoElement, div, prelude::*, px};

use crate::ui::theme::rgb;
use crate::ui::components::{settings_command_button, SettingsButtonTone};
use crate::{RepositoryView, ui::theme as ui_theme};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalSshKey {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    pub(crate) from_ssh_config: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SshDiscoveryResult {
    pub(crate) keys: Vec<LocalSshKey>,
    pub(crate) agent_identities: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SshCredentialDiscoveryState {
    pub(crate) loading: bool,
    pub(crate) request_id: u64,
    pub(crate) result: Option<SshDiscoveryResult>,
    pub(crate) error: Option<String>,
}

/// 只读取公钥注释、私钥文件头和 SSH 配置路径，不读取或保存私钥正文。
pub(crate) fn discover_local_ssh_credentials() -> Result<SshDiscoveryResult, String> {
    let user_dirs = UserDirs::new().ok_or_else(|| khaslana::ui_i18n::text(domain_ui_resources::CANNOT_LOCATE_THE_CURRENT_USER_S_HOME_DIRECTORY).to_string())?;
    Ok(discover_local_ssh_credentials_in(user_dirs.home_dir()))
}

fn discover_local_ssh_credentials_in(home: &Path) -> SshDiscoveryResult {
    let ssh_dir = home.join(".ssh");
    let config_paths = ssh_config_identity_files(&ssh_dir.join("config"), home);
    let mut paths = BTreeSet::new();

    if let Ok(entries) = fs::read_dir(&ssh_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && looks_like_private_key(&path) {
                paths.insert(path);
            }
        }
    }
    for path in &config_paths {
        if path.is_file() && looks_like_private_key(path) {
            paths.insert(path.clone());
        }
    }

    let mut keys = paths
        .into_iter()
        .map(|path| {
            let label = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("SSH 私钥")
                .to_string();
            LocalSshKey {
                from_ssh_config: config_paths.contains(&path),
                path,
                label,
            }
        })
        .collect::<Vec<_>>();
    keys.sort_by(|a, b| {
        b.from_ssh_config
            .cmp(&a.from_ssh_config)
            .then_with(|| a.label.cmp(&b.label))
    });

    SshDiscoveryResult {
        keys,
        agent_identities: ssh_agent_identities(),
    }
}

fn ssh_config_identity_files(config_path: &Path, home: &Path) -> BTreeSet<PathBuf> {
    let Ok(config) = fs::read_to_string(config_path) else {
        return BTreeSet::new();
    };
    config
        .lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            let (key, value) = line.split_once(char::is_whitespace)?;
            if !key.eq_ignore_ascii_case("IdentityFile") {
                return None;
            }
            let value = value.trim().trim_matches(['"', '\'']);
            if value.is_empty() || value.contains('%') {
                return None;
            }
            Some(expand_ssh_path(value, home))
        })
        .collect()
}

fn expand_ssh_path(value: &str, home: &Path) -> PathBuf {
    if value == "~" {
        return home.to_path_buf();
    }
    if let Some(relative) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return home.join(relative);
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

fn looks_like_private_key(path: &Path) -> bool {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pub"))
    {
        return false;
    }
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut sample = Vec::with_capacity(4096);
    if file.take(4096).read_to_end(&mut sample).is_err() {
        return false;
    }
    sample
        .windows(b"PRIVATE KEY-----".len())
        .any(|window| window == b"PRIVATE KEY-----")
}

pub(crate) fn validate_ssh_private_key_path(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(khaslana::ui_i18n::text(domain_ui_resources::THE_SSH_PRIVATE_KEY_FILE_DOES_NOT_EXIST_OR_IS_NOT_A_REGULAR_FILE).into());
    }
    if !looks_like_private_key(path) {
        return Err(khaslana::ui_i18n::text(domain_ui_resources::THE_SELECTED_FILE_IS_NOT_A_RECOGNIZED_OPENSSH_PEM_PRIVATE_KEY_DO_NOT_SELECT_A_PUB_PUB).into());
    }
    Ok(())
}

pub(crate) fn ssh_username_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next()?;
        return authority
            .rsplit_once('@')
            .map(|(username, _)| username)
            .filter(|username| !username.is_empty())
            .map(str::to_string);
    }
    let (username, host_and_path) = url.split_once('@')?;
    (host_and_path.contains(':') && !username.is_empty()).then(|| username.to_string())
}

/// 将常见的 HTTP(S) Git 远端地址转换为 SCP 风格 SSH 地址。
pub(crate) fn http_remote_to_ssh(url: &str, username: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let (authority, path) = rest.split_once('/')?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if authority.starts_with('[') {
        authority.split_once(']')?.0.trim_start_matches('[')
    } else {
        authority.split(':').next()?
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    let username = username.trim();
    let username = if username.is_empty() { "git" } else { username };
    if host.contains(':') {
        Some(format!("ssh://{username}@[{host}]/{path}"))
    } else {
        Some(format!("{username}@{host}:{path}"))
    }
}

/// SSH 与 HTTPS 的端口没有通用映射，转换时只保留主机和仓库路径。
pub(crate) fn ssh_remote_to_https(url: &str) -> Option<String> {
    let url = url.trim();
    if url.chars().any(char::is_whitespace) || url.contains(['\\', '?', '#']) {
        return None;
    }
    let (authority, path, explicit_scheme) = if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/')?;
        (authority, path, true)
    } else {
        let (username, rest) = url.split_once('@')?;
        if username.is_empty() || username.contains(['/', ':']) {
            return None;
        }
        let (host, path) = if rest.starts_with('[') {
            let end = rest.find(']')?;
            (&rest[..=end], rest[end + 1..].strip_prefix(':')?)
        } else {
            rest.split_once(':')?
        };
        (host, path, false)
    };
    let authority = if explicit_scheme {
        if let Some((username, host)) = authority.split_once('@') {
            if username.is_empty() || username.contains(':') {
                return None;
            }
            host
        } else {
            authority
        }
    } else {
        authority
    };
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        authority[1..end].parse::<std::net::Ipv6Addr>().ok()?;
        (&authority[..=end], &authority[end + 1..])
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, ""), |(host, _)| (host, &authority[host.len()..]));
        if host.is_empty()
            || !host
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
        {
            return None;
        }
        (host, port)
    };
    if !port.is_empty() {
        if !explicit_scheme || port.strip_prefix(':')?.parse::<u16>().ok()? == 0 {
            return None;
        }
    }
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

fn ssh_agent_identities() -> Vec<String> {
    let mut command = Command::new("ssh-add");
    command.arg("-l");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(output) = command.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

impl RepositoryView {
    pub(crate) fn render_ssh_credential_discovery(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = &self.ssh_credential_discovery;
        let detect_label = if state.loading {
            khaslana::ui_i18n::text(domain_ui_resources::DETECTING_LOCAL_SSH_IDENTITIES)
        } else {
            khaslana::ui_i18n::text(domain_ui_resources::DETECT_LOCAL_SSH_IDENTITIES)
        };
        let mut panel = div()
            .flex()
            .flex_none()
            .min_w(px(0.0))
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_sm()
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_PANEL))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .w_full()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .min_w(px(0.0))
                            .whitespace_normal()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .child(khaslana::ui_i18n::text(domain_ui_resources::LOCAL_SSH_IDENTITIES)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .child(khaslana::ui_i18n::text(domain_ui_resources::FIND_PRIVATE_KEYS_IN_SSH_IDENTITYFILE_ENTRIES_IN_SSH_CONFIG_AND_IDENTITIES_LOADED_IN)),
                            ),
                    )
                    .child(self.button(
                        detect_label,
                        !state.loading && !self.busy,
                        |this, _, _| this.discover_ssh_credentials(),
                        cx,
                    )),
            );

        if let Some(error) = state.error.clone() {
            panel = panel.child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::DESTRUCTIVE))
                    .child(error),
            );
        }

        if let Some(result) = state.result.as_ref() {
            if !result.agent_identities.is_empty() {
                let count = result.agent_identities.len();
                panel = panel.child(
                    div()
                        .id("ssh-discovery-agent")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_2()
                        .rounded_sm()
                        .bg(rgb(ui_theme::STATE_HOVER))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .whitespace_normal()
                                .text_size(px(12.0))
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .child(khaslana::ui_i18n::format(domain_ui_resources::SSH_AGENT_IDENTITIES_LOADED, &[("count", &format!("{}", count))])),
                        )
                        .child(settings_command_button(
                            "ssh-discovery-use-agent",
                            if self.credential_use_ssh_agent { khaslana::ui_i18n::text(domain_ui_resources::AGENT_SELECTED) } else { khaslana::ui_i18n::text(domain_ui_resources::USE_AGENT) },
                            if self.credential_use_ssh_agent { SettingsButtonTone::SelectedTab } else { SettingsButtonTone::Secondary },
                            !self.busy,
                            cx,
                        ).on_click(cx.listener(|this, _, _, cx| {
                            this.use_discovered_ssh_agent();
                            cx.notify();
                        }))),
                );
            }

            for key in result.keys.iter().take(8) {
                let path = key.path.clone();
                let selected = !self.credential_use_ssh_agent
                    && Path::new(self.credential_key_path.value.trim()) == path;
                let source = if key.from_ssh_config {
                    "SSH config"
                } else {
                    "~/.ssh"
                };
                panel = panel.child(
                    div()
                        // 相同文案的按钮必须由私钥身份隔离，否则多行会共用交互状态。
                        .id(format!("ssh-discovery-key-{}", path.display()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(if selected { ui_theme::PRIMARY } else { ui_theme::BORDER_MUTED }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .whitespace_normal()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                        .child(format!("{} · {source}", key.label)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(10.0))
                                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                        .child(path.display().to_string()),
                                ),
                        )
                        .child(settings_command_button(
                            format!("ssh-discovery-use-key-{}", path.display()),
                            if selected { khaslana::ui_i18n::text(domain_ui_resources::SELECTED) } else { khaslana::ui_i18n::text(domain_ui_resources::USE_IDENTITY) },
                            if selected { SettingsButtonTone::SelectedTab } else { SettingsButtonTone::Secondary },
                            !self.busy,
                            cx,
                        ).on_click(cx.listener(move |this, _, _, cx| {
                            this.use_discovered_ssh_key(path.clone());
                            cx.notify();
                        }))),
                );
            }

            if result.agent_identities.is_empty() && result.keys.is_empty() && !state.loading {
                panel = panel.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(domain_ui_resources::NO_USABLE_IDENTITIES_FOUND_USE_SELECT_PRIVATE_KEY_FILE_BELOW_TO_SPECIFY_ONE_MANUALLY)),
                );
            }
        }

        if self.credential_use_ssh_agent || !self.credential_key_path.value.trim().is_empty() {
            panel = panel.child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(domain_ui_resources::THE_FORM_BELOW_HAS_BEEN_FILLED_IN_CONFIRM_THE_REMOTE_AND_USERNAME_THEN_CLICK_SAVE_TO)),
            );
        }

        panel
    }
}

#[cfg(test)]
#[path = "tests/ssh_credentials.rs"]
mod conversion_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_private_keys_and_config_identity_files() {
        let temp = tempfile::tempdir().unwrap();
        let ssh = temp.path().join(".ssh");
        fs::create_dir_all(&ssh).unwrap();
        fs::write(
            ssh.join("id_ed25519"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        )
        .unwrap();
        fs::write(ssh.join("id_ed25519.pub"), "ssh-ed25519 public").unwrap();
        fs::write(
            ssh.join("work_key"),
            "-----BEGIN RSA PRIVATE KEY-----\nsecret\n",
        )
        .unwrap();
        fs::write(
            ssh.join("config"),
            "Host work\n  IdentityFile ~/.ssh/work_key\n",
        )
        .unwrap();

        let result = discover_local_ssh_credentials_in(temp.path());

        assert_eq!(result.keys.len(), 2);
        assert!(
            result
                .keys
                .iter()
                .any(|key| key.label == "work_key" && key.from_ssh_config)
        );
        assert!(!result.keys.iter().any(|key| key.label.ends_with(".pub")));
        assert!(validate_ssh_private_key_path(&ssh.join("id_ed25519")).is_ok());
        assert!(validate_ssh_private_key_path(&ssh.join("id_ed25519.pub")).is_err());
    }

    #[test]
    fn expands_home_and_relative_identity_paths() {
        let home = Path::new("C:/Users/tester");
        assert_eq!(
            expand_ssh_path("~/.ssh/id_ed25519", home),
            home.join(".ssh/id_ed25519")
        );
        assert_eq!(expand_ssh_path("keys/work", home), home.join("keys/work"));
    }

    #[test]
    fn extracts_username_from_common_ssh_urls() {
        assert_eq!(
            ssh_username_from_url("git@github.com:owner/repo.git").as_deref(),
            Some("git")
        );
        assert_eq!(
            ssh_username_from_url("ssh://alice@example.com/repo").as_deref(),
            Some("alice")
        );
        assert_eq!(ssh_username_from_url("https://example.com/repo"), None);
    }

    #[test]
    fn converts_common_https_remote_to_ssh() {
        assert_eq!(
            http_remote_to_ssh("https://github.com/owner/repo.git", "git").as_deref(),
            Some("git@github.com:owner/repo.git")
        );
        assert_eq!(
            http_remote_to_ssh("https://git.example.com:8443/team/repo.git", "alice").as_deref(),
            Some("alice@git.example.com:team/repo.git")
        );
        assert_eq!(http_remote_to_ssh("git@example.com:repo.git", "git"), None);
    }
}
