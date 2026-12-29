//! 版本自动更新核心模块。
//!
//! 负责更新清单解析、版本比较、下载、SHA-256 校验和 staging 解压。
//! 不涉及 UI 状态和交互，由 `main.rs` 通过后台任务调用。

use crate::types::domain_ui_resources;
use std::collections::HashMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use semver::Version;
use sha2::{Digest as _, Sha256};

use crate::proxy::{NetworkProxySettings, http::{self, RequestError}};
use crate::types::{GitError, Result};
use crate::ui_i18n::LocalizedMessage;
use std::time::Duration;

// ── 数据结构 ──────────────────────────────────────────────────────────────

/// 更新包下载的体积上限（字节）。manifest 声明的 size 或服务器返回的
/// Content-Length 超过该值直接拒绝，防止被劫持的下载源无限流写满磁盘。
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// 从 `khaslana-update.json` 反序列化的更新清单。
#[derive(Clone, Debug, serde::Deserialize)]
pub struct UpdateManifest {
    pub schema: u32,
    pub channel: String,
    /// 语义版本号字符串（不带 `v`），例如 `"0.2.0"`。
    pub version: String,
    pub published_at: String,
    pub notes: String,
    /// 平台到下载资产的映射，键如 `"windows-x86_64"`。
    pub platforms: HashMap<String, UpdatePlatformAsset>,
}

/// 单个平台的下载资产信息。
#[derive(Clone, Debug, serde::Deserialize)]
pub struct UpdatePlatformAsset {
    /// CNB 主下载地址。
    pub archive_url: String,
    /// GitHub 兜底下载地址。
    pub fallback_archive_url: String,
    /// zip 文件的 SHA-256 小写十六进制摘要。
    pub sha256: String,
    /// zip 文件字节大小。
    pub size: u64,
}

/// 更新检查结果。
#[derive(Clone, Debug)]
pub enum UpdateCheckResult {
    /// 有可用更新。
    UpdateAvailable {
        manifest: UpdateManifest,
        asset: UpdatePlatformAsset,
    },
    /// 当前已是最新版本。
    UpToDate,
    /// 用户已跳过此版本。
    SkippedVersion,
}

// ── 公开函数 ──────────────────────────────────────────────────────────────

/// 当前应用的语义版本号，来自 Cargo 编译时注入。
pub fn current_version() -> Version {
    env!("CARGO_PKG_VERSION")
        .parse()
        .unwrap_or(Version::new(0, 0, 0))
}

pub fn installer_failure_message(error: &std::io::Error) -> String {
    crate::ui_i18n::format_in(
        crate::language::UiLanguagePreference::System.resolve(),
        domain_ui_resources::KLADO_INSTALL_FAILED,
        &[("error", &error.to_string())],
    )
}

/// 发布渠道身份不依赖界面语言，避免译文改变徽标状态或更新策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateChannel {
    Stable,
    Beta,
}

pub fn current_update_channel() -> UpdateChannel {
    if current_version().pre.is_empty() { UpdateChannel::Stable } else { UpdateChannel::Beta }
}

/// 兼容现有展示调用；业务判断使用 `current_update_channel`。
pub fn current_channel() -> &'static str {
    match current_update_channel() {
        UpdateChannel::Stable => crate::ui_i18n::text(domain_ui_resources::STABLE),
        UpdateChannel::Beta => crate::ui_i18n::text(domain_ui_resources::BETA),
    }
}

/// 当前版本的版本说明（发版流水线经 `KHASLANA_RELEASE_NOTES` 环境变量在编译期
/// 注入；本地开发构建或未配置时为空，由 UI 显示占位文案）。
pub fn current_release_notes() -> &'static str {
    option_env!("KHASLANA_RELEASE_NOTES").unwrap_or("")
}

/// 正式版清单下载源：CNB 优先，GitHub 兜底。
/// 该文件永远指向最新**正式版**——旧版本客户端只读它，内容不得混入测试版。
pub fn default_manifest_sources() -> Vec<String> {
    vec![
        "https://cnb.cool/suhoan/khaslana-release/-/git/raw/master/khaslana-update.json"
            .to_string(),
        "https://github.com/Neglecton/khaslana/releases/latest/download/khaslana-update.json"
            .to_string(),
    ]
}

/// 测试版清单下载源：仅 CNB（GitHub 无固定的「最新预发布」下载 URL）。
/// 该文件指向最新**任意版本**（正式或测试版）：正式版发版时同步更新它，
/// 测试版用户因此始终能前进到最新正式版。
pub fn beta_manifest_sources() -> Vec<String> {
    vec![
        "https://cnb.cool/suhoan/khaslana-release/-/git/raw/master/khaslana-update-beta.json"
            .to_string(),
    ]
}

/// 按更新偏好组合清单下载源（逐源尝试，首个成功即止）：
/// - 未勾选测试版：与旧客户端完全一致（CNB 正式清单 → GitHub 兜底）；
/// - 勾选测试版：先取测试版清单（CNB），失败（404/网络）自然滑落到正式清单，
///   测试版用户不失联。
pub fn manifest_sources_for(preferences: &crate::storage::UpdatePreferences) -> Vec<String> {
    if preferences.include_beta {
        let mut sources = beta_manifest_sources();
        sources.extend(default_manifest_sources());
        sources
    } else {
        default_manifest_sources()
    }
}

/// 检查是否有可用更新。
///
/// 逐源尝试 GET manifest JSON；第一个成功返回即停止。
/// 解析后与 `current_version()` 比较，跳过已忽略版本。
pub fn check_for_update(
    sources: &[String],
    preferences: &crate::storage::UpdatePreferences,
    proxy_settings: &NetworkProxySettings,
) -> Result<UpdateCheckResult> {
    let manifest = fetch_manifest(sources, proxy_settings)?;
    evaluate_manifest(
        &manifest,
        &current_version(),
        preferences.skipped_version.as_deref(),
        preferences.include_beta,
    )
}

/// 对已取得的清单做版本评估（纯函数，供单测）。
///
/// - 正式模式（`include_beta=false`）下若清单版本带预发布段（如 `1.1.0-beta.1`），
///   视为 UpToDate——防御误配置把测试版写入正式清单推给未勾选用户（含旧客户端
///   行为对齐：旧客户端无此防御，正式清单由发布流水线保证只写正式版）；
/// - 预发布语义复用 semver 排序：`1.1.0-beta.1 < 1.1.0`，测试版用户在正式版
///   发布后会被自然引导升级；
/// - `skipped_version` 对任意渠道版本号按精确相等生效。
pub fn evaluate_manifest(
    manifest: &UpdateManifest,
    current: &Version,
    skipped_version: Option<&str>,
    include_beta: bool,
) -> Result<UpdateCheckResult> {
    // 清单格式校验
    if manifest.schema != 1 {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNSUPPORTED_UPDATE_MANIFEST_FORMAT_SCHEMA_ONLY_SCHEMA_1_IS_SUPPORTED, &[("value0", &format!("{}", manifest.schema))])));
    }

    // 平台校验
    let asset = manifest.platforms.get("windows-x86_64").cloned();
    let asset = asset.ok_or_else(|| {
        GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::AUTOMATIC_UPDATES_ARE_NOT_SUPPORTED_ON_THIS_PLATFORM_MISSING_WINDOWS_X86_64_DOWNLOAD, &[]))
    })?;

    // 版本比较
    let remote_version: Version = manifest
        .version
        .parse()
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::INVALID_VERSION_IN_THE_UPDATE_MANIFEST, &[("err", &format!("{}", err))])))?;

    if !include_beta && !remote_version.pre.is_empty() {
        return Ok(UpdateCheckResult::UpToDate);
    }

    if &remote_version <= current {
        return Ok(UpdateCheckResult::UpToDate);
    }

    // 跳过版本检查
    if let Some(skipped) = skipped_version {
        let skipped: Version = skipped
            .parse()
            .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::INVALID_SKIPPED_VERSION, &[("err", &format!("{}", err))])))?;
        if remote_version == skipped {
            return Ok(UpdateCheckResult::SkippedVersion);
        }
    }

    Ok(UpdateCheckResult::UpdateAvailable {
        manifest: manifest.clone(),
        asset,
    })
}

/// 下载更新 zip 到配置目录下的 `updates/downloads/`。
///
/// 先尝试 CNB 主地址，失败后尝试 GitHub 兜底地址。
/// 流式写入 `.part` 临时文件，完成后 rename 为正式文件。
/// 同时计算 SHA-256 摘要，返回 zip 路径和实际摘要。
///
/// 如果传入 `on_progress`，下载过程中会定期回调 `(已下载字节, 总字节)`。
pub fn download_update(
    asset: &UpdatePlatformAsset,
    config_dir: &Path,
    proxy_settings: &NetworkProxySettings,
    on_progress: Option<&dyn Fn(u64, u64)>,
) -> Result<(PathBuf, String)> {
    check_download_size(asset.size)?;
    let downloads_dir = config_dir.join("updates").join("downloads");
    fs::create_dir_all(&downloads_dir)?;

    // 仅保留发布产物文件名，签名参数、片段及重定向地址不进入本地路径。
    let primary = http::target_url(&asset.archive_url)?;
    let zip_filename = primary.path_segments().and_then(|mut parts| parts.next_back())
        .filter(|name| name.ends_with(".zip") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b)))
        .unwrap_or("khaslana-update.zip");
    let zip_path = downloads_dir.join(zip_filename);
    let part_path = zip_path.with_extension("zip.part");

    // 尝试主 URL，失败后兜底
    let urls = [&asset.archive_url, &asset.fallback_archive_url];
    let mut last_err = None;

    for url in urls {
        let result = match http::download(proxy_settings, url, Duration::from_secs(120)) {
            Ok(response) => write_download(response, &part_path, asset.size, on_progress),
            Err(RequestError::Policy(error)) => return Err(error),
            Err(RequestError::Transport(error)) => Err(GitError::Localized(LocalizedMessage::new(
                domain_ui_resources::FAILED_TO_DOWNLOAD_THE_UPDATE_PACKAGE,
                &[("url", &source_origin(url)), ("err", &http::safe_error(&error))],
            ))),
        };
        match result {
            Ok(digest_hex) => {
                // 成功，rename .part → 正式文件
                if zip_path.exists() {
                    fs::remove_file(&zip_path)?;
                }
                fs::rename(&part_path, &zip_path)?;
                return Ok((zip_path, digest_hex));
            }
            Err(err) => {
                last_err = Some(err);
                // 清理失败的部分文件
                let _ = fs::remove_file(&part_path);
                continue;
            }
        }
    }

    Err(last_err.unwrap_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_DOWNLOAD_THE_UPDATE_PACKAGE_NO_AVAILABLE_SOURCES, &[]))))
}

/// 独立校验文件的 SHA-256 摘要。
///
/// `expected` 为小写十六进制字符串。
pub fn verify_sha256(path: &Path, expected: &str) -> Result<bool> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let actual = digest_hex(&digest);
    Ok(actual == expected)
}

/// 解压更新 zip 到 staging 目录。
///
/// staging 目录为 `config_dir/updates/staging/v{version}/`。
/// 验证解压后包含 `khaslana.exe` 和 `khaslana_updater.exe`。
pub fn prepare_staging(zip_path: &Path, version: &str, config_dir: &Path) -> Result<PathBuf> {
    let staging_dir = config_dir
        .join("updates")
        .join("staging")
        .join(format!("v{version}"));

    if staging_dir.exists() {
        fs::remove_dir_all(&staging_dir)?;
    }
    fs::create_dir_all(&staging_dir)?;

    // 解压 zip
    let mut archive = zip::ZipArchive::new(fs::File::open(zip_path)?)
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_EXTRACT_THE_UPDATE_PACKAGE, &[("err", &format!("{}", err))])))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_READ_AN_UPDATE_PACKAGE_ENTRY, &[("err", &format!("{}", err))])))?;
        let entry_name = entry.name().to_string();

        // 安全检查：跳过绝对路径、路径遍历，以及 Windows 盘符/反斜杠条目
        // （如 `C:evil`、`..\evil`，`PathBuf::join` 对带盘符前缀的相对路径
        // 会截断基础路径，导致写出 staging 目录之外）。
        if entry_name.starts_with('/')
            || entry_name.contains("..")
            || entry_name.contains(':')
            || entry_name.contains('\\')
        {
            continue;
        }

        let out_path = staging_dir.join(&entry_name);

        // 确保父目录存在
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }

        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            let mut out_file = fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_file)?;
        }
    }

    // 验证关键文件存在
    let exe_path = staging_dir.join("khaslana.exe");
    let updater_path = staging_dir.join("khaslana_updater.exe");

    if !exe_path.exists() {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_UPDATE_PACKAGE_IS_MISSING_KHASLANA_EXE, &[])));
    }
    if !updater_path.exists() {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_UPDATE_PACKAGE_IS_MISSING_KHASLANA_UPDATER_EXE, &[])));
    }

    Ok(staging_dir)
}

// ── 内部函数 ──────────────────────────────────────────────────────────────

/// 从多个源逐个尝试 GET manifest JSON，返回第一个成功解析的结果。
fn fetch_manifest(
    sources: &[String],
    proxy_settings: &NetworkProxySettings,
) -> Result<UpdateManifest> {
    let mut last_err = None;

    for source in sources {
        let (message, error) = match http::download(proxy_settings, source, Duration::from_secs(15)) {
            Ok(mut response) => match response.body_mut().read_json::<UpdateManifest>() {
                Ok(manifest) => return Ok(manifest),
                Err(error) => (domain_ui_resources::FAILED_TO_PARSE_THE_UPDATE_MANIFEST, error),
            },
            Err(RequestError::Policy(error)) => return Err(error),
            Err(RequestError::Transport(error)) => (domain_ui_resources::FAILED_TO_DOWNLOAD_THE_UPDATE_MANIFEST, error),
        };
        last_err = Some(GitError::Localized(LocalizedMessage::new(message, &[
            ("source", &source_origin(source)), ("err", &http::safe_error(&error)),
        ])));
    }

    Err(last_err.unwrap_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_FETCH_THE_UPDATE_MANIFEST, &[]))))
}

/// 下载诊断只显示源站，避免透出查询签名、路径参数或用户信息。
fn source_origin(source: &str) -> String {
    url::Url::parse(source).map(|url| url.origin().ascii_serialization()).unwrap_or_default()
}

fn check_download_size(content_length: u64) -> Result<()> {
    if content_length > MAX_DOWNLOAD_BYTES {
        return Err(GitError::Localized(LocalizedMessage::new(
            domain_ui_resources::INVALID_UPDATE_PACKAGE_SIZE_BYTES_LIMIT_DOWNLOAD_CANCELLED,
            &[("content_length", &content_length.to_string()), ("MAX_DOWNLOAD_BYTES", &MAX_DOWNLOAD_BYTES.to_string())],
        )));
    }
    Ok(())
}

/// 流式下载文件并同时计算 SHA-256。
///
/// 返回 SHA-256 小写十六进制摘要。
/// `total_size` 用于进度回调；如果未知则传 0。
/// `on_progress` 每写入约 64KB 时回调 `(已下载字节, 总字节)`。
fn write_download(
    response: http::HttpResponse,
    dest: &Path,
    total_size: u64,
    on_progress: Option<&dyn Fn(u64, u64)>,
) -> Result<String> {
    // 尝试从 Content-Length 获取总大小，并施加体积上限。
    let content_length = response
        .headers()
        .get("Content-Length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(total_size);
    check_download_size(content_length)?;

    let mut file = fs::File::create(dest)?;
    let mut hasher = Sha256::new();
    let mut body = response.into_body();
    let mut reader = body.as_reader();
    let mut buf = [0u8; 8192];
    let mut downloaded: u64 = 0;
    let mut progress_counter: u64 = 0;
    // 每 8 次 read（约 64KB）回调一次进度，避免过于频繁
    const PROGRESS_REPORT_INTERVAL: u64 = 8;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        downloaded += n as u64;
        // 服务器未提供或谎报 Content-Length 时按实际字节数兜底截断。
        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UPDATE_PACKAGE_DOWNLOAD_EXCEEDED_THE_SIZE_LIMIT_BYTES_CANCELLED, &[("MAX_DOWNLOAD_BYTES", &format!("{}", MAX_DOWNLOAD_BYTES))])));
        }
        progress_counter += 1;
        if progress_counter >= PROGRESS_REPORT_INTERVAL {
            progress_counter = 0;
            if let Some(cb) = on_progress {
                cb(downloaded, content_length);
            }
        }
    }

    // 最终进度回调
    if let Some(cb) = on_progress {
        cb(downloaded, content_length);
    }

    let digest = hasher.finalize();
    Ok(digest_hex(&digest))
}

/// 把 SHA-256 摘要字节编码为小写十六进制字符串。
fn digest_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ── 单元测试 ──────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "tests/update.rs"]
mod tests;
