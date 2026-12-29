//! 本视图独立的语义消息资源；用户数据仅通过具名参数传入。
use khaslana::ui_i18n::UiMessage;

pub const THE_TEST_WILL_CONNECT_TO_THE_CURRENT_REMOTE_REMOTE: UiMessage = UiMessage::new("views.proxy_view.the_test_will_connect_to_the_current_remote_remote", "测试将连接当前远端：{remote}", "The test will connect to the current remote: {remote}");
pub const OPEN_A_REPOSITORY_WITH_A_REMOTE_BEFORE_TESTING_THE_PROXY: UiMessage = UiMessage::new("views.proxy_view.open_a_repository_with_a_remote_before_testing_the_proxy", "测试代理需要先打开带远端的仓库", "Open a repository with a remote before testing the proxy");
pub const PROXY_MODE: UiMessage = UiMessage::new("views.proxy_view.proxy_mode", "代理模式", "Proxy mode");
pub const MODE: UiMessage = UiMessage::new("views.proxy_view.mode", "模式", "Mode");
pub const NO_PROXY: UiMessage = UiMessage::new("views.proxy_view.no_proxy", "不使用代理", "No proxy");
pub const USE_SYSTEM_PROXY: UiMessage = UiMessage::new("views.proxy_view.use_system_proxy", "使用系统代理", "Use system proxy");
pub const CUSTOM_PROXY: UiMessage = UiMessage::new("views.proxy_view.custom_proxy", "自定义代理", "Custom proxy");
pub const CUSTOM_ADDRESSES: UiMessage = UiMessage::new("views.proxy_view.custom_addresses", "自定义地址", "Custom addresses");
pub const FOR_NOW_INCLUDE_PROXY_AUTHENTICATION_IN_THE_URL_FOR_EXAMPLE: UiMessage = UiMessage::new("views.proxy_view.for_now_include_proxy_authentication_in_the_url_for_example", "SSH 可通过 HTTP 或 HTTPS 代理建立 CONNECT 隧道。SOCKS5 栏也支持 SOCKS5H。代理用户名和密码随 URL 保存在本机配置中。内置 Edge 仅支持一个免认证代理。", "SSH can use CONNECT through HTTP or HTTPS proxies. The SOCKS5 field also accepts SOCKS5H. Usernames and passwords are saved locally with the proxy URL. Built-in Edge supports one proxy without authentication.");
pub const HTTP_PROXY: UiMessage = UiMessage::new("views.proxy_view.http_proxy", "HTTP 代理", "HTTP proxy");
pub const HTTPS_PROXY: UiMessage = UiMessage::new("views.proxy_view.https_proxy", "HTTPS 代理", "HTTPS proxy");
pub const SOCKS5_PROXY: UiMessage = UiMessage::new("views.proxy_view.socks5_proxy", "SOCKS5 代理", "SOCKS5 proxy");
pub const EXCLUSIONS: UiMessage = UiMessage::new("views.proxy_view.exclusions", "不使用代理的地址", "Proxy exclusions");
pub const EXCLUSIONS_HELP: UiMessage = UiMessage::new("views.proxy_view.exclusions_help", "用换行或逗号分隔 IP、CIDR 网段和域名。*.example.com 只匹配子域。网段仅匹配直接输入的 IP。", "Separate IP addresses, CIDR ranges and domains with commas or new lines. *.example.com matches subdomains only. Ranges match literal IP addresses only.");
pub const RECOMMENDED: UiMessage = UiMessage::new("views.proxy_view.recommended", "添加推荐项", "Add recommended rules");
pub const CLEAR: UiMessage = UiMessage::new("views.proxy_view.clear", "清空", "Clear");
pub const CONNECTION_TEST: UiMessage = UiMessage::new("views.proxy_view.connection_test", "连接测试", "Connection test");
pub const TEST_THE_PROXY_CONNECTION_BEFORE_SAVING: UiMessage = UiMessage::new("views.proxy_view.test_the_proxy_connection_before_saving", "用当前表单测试本机 Git 远端。测试不会保存设置或断开设备。", "Test the local Git remote with this draft. Testing does not save settings or disconnect devices.");
pub const CURRENT_REMOTE: UiMessage = UiMessage::new("views.proxy_view.current_remote", "当前远端", "Current remote");
pub const TEST_PROXY: UiMessage = UiMessage::new("views.proxy_view.test_proxy", "测试代理", "Test proxy");
pub const SAVE: UiMessage = UiMessage::new("views.proxy_view.save", "保存", "Save");
pub const PROXY_SETTINGS_SAVED: UiMessage = UiMessage::new("views.proxy_view.proxy_settings_saved", "代理设置已保存", "Proxy settings saved");
pub const AN_OPERATION_IS_IN_PROGRESS_PLEASE_WAIT: UiMessage = UiMessage::new("views.proxy_view.an_operation_is_in_progress_please_wait", "当前操作进行中，请稍候", "An operation is in progress. Please wait.");
pub const GIT_NETWORK_OPERATIONS_CONNECT_DIRECTLY_IGNORING_GIT_CONFIGURATION_AND_ENVIRONMENT: UiMessage = UiMessage::new("views.proxy_view.git_network_operations_connect_directly_ignoring_git_configuration_and_environment", "本机 Git、应用请求和设备 SSH 显式直连，忽略 Git 配置和环境变量中的代理。", "Local Git, app requests and device SSH connect directly, ignoring proxies in Git settings and environment variables.");
pub const USE_LIBGIT2_AUTOMATIC_PROXY_SELECTION_GIT_PROXY_CONFIGURATION_FIRST_THEN: UiMessage = UiMessage::new("views.proxy_view.use_libgit2_automatic_proxy_selection_git_proxy_configuration_first_then", "本机 Git 优先读取 Git 配置，其次读取环境变量。应用请求读取环境变量。设备 SSH 检查 Git 的 http.proxy 和环境变量，优先用 SOCKS5 或 SOCKS5H，其次是 HTTP，最后是 HTTPS。", "Local Git checks Git settings before environment variables. App requests use the environment. Device SSH checks Git http.proxy and the environment, preferring SOCKS5 or SOCKS5H, then HTTP, then HTTPS.");
pub const SELECT_A_CUSTOM_PROXY_BY_REMOTE_PROTOCOL_HTTP_HTTPS_REMOTES: UiMessage = UiMessage::new("views.proxy_view.select_a_custom_proxy_by_remote_protocol_http_https_remotes", "本机 Git、应用请求和设备 SSH 按目标协议选用首个已填的代理，失败不换代理或直连。HTTP 请求按 HTTP → SOCKS5 → HTTPS 选择。HTTPS 请求按 HTTPS → HTTP → SOCKS5 选择。SSH 按 SOCKS5 → HTTP → HTTPS 选择。", "Local Git, app requests and device SSH use the first configured proxy with no fallback. HTTP requests use HTTP → SOCKS5 → HTTPS. HTTPS requests use HTTPS → HTTP → SOCKS5. SSH uses SOCKS5 → HTTP → HTTPS.");

#[cfg(test)]
const ALL_MESSAGES: &[UiMessage] = &[
    THE_TEST_WILL_CONNECT_TO_THE_CURRENT_REMOTE_REMOTE,
    OPEN_A_REPOSITORY_WITH_A_REMOTE_BEFORE_TESTING_THE_PROXY,
    PROXY_MODE,
    MODE,
    NO_PROXY,
    USE_SYSTEM_PROXY,
    CUSTOM_PROXY,
    CUSTOM_ADDRESSES,
    FOR_NOW_INCLUDE_PROXY_AUTHENTICATION_IN_THE_URL_FOR_EXAMPLE,
    HTTP_PROXY,
    HTTPS_PROXY,
    SOCKS5_PROXY,
    EXCLUSIONS,
    EXCLUSIONS_HELP,
    RECOMMENDED,
    CLEAR,
    CONNECTION_TEST,
    TEST_THE_PROXY_CONNECTION_BEFORE_SAVING,
    CURRENT_REMOTE,
    TEST_PROXY,
    SAVE,
    PROXY_SETTINGS_SAVED,
    AN_OPERATION_IS_IN_PROGRESS_PLEASE_WAIT,
    GIT_NETWORK_OPERATIONS_CONNECT_DIRECTLY_IGNORING_GIT_CONFIGURATION_AND_ENVIRONMENT,
    USE_LIBGIT2_AUTOMATIC_PROXY_SELECTION_GIT_PROXY_CONFIGURATION_FIRST_THEN,
    SELECT_A_CUSTOM_PROXY_BY_REMOTE_PROTOCOL_HTTP_HTTPS_REMOTES,
];

#[cfg(test)]
#[path = "../tests/view_resources.rs"]
mod tests;
