//! 远端仅执行固定探测、只读元数据查询及 Git。参数不经本机 shell，也不通过 SSH 环境转发。
use super::{CommandOutput, INVALID_ARGUMENT, MAX_PATH, PROTOCOL, Result, directory, error};
use base64::{Engine, engine::general_purpose::STANDARD};

pub(super) struct Command<'a> {
    pub exec: String,
    pub header: Vec<u8>,
    pub stdin: &'a [u8],
}

// 默认 PowerShell 也可能在 PATH 中找到 Git for Windows 的 sh。用 POSIX 环境赋值语法
// 同时验证登录 shell，避免在 PowerShell 上运行以 POSIX 规则转义的后续命令。
const POSIX_PROBE: &str = r#"GIT_TERMINAL_PROMPT=0 sh -c 'printf "KLADO_POSIX\n"; git --version'"#;
const WINDOWS_PROBE: &str = r#"# klado:probe
$ErrorActionPreference = 'Stop'
[Console]::Write("KLADO_WINDOWS`n")
git.exe --version
exit $LASTEXITCODE
"#;

const POSIX_LIST: &str = r#"# klado:list
unset CDPATH
p=${1:-"$HOME"}
case "$p" in /*) ;; *) p=./$p ;; esac
cd -P "$p" && [ -r . ] && [ -x . ] || exit 1
printf "%s\0" "$PWD"
for d in .[!.]* ..?* *; do
    if [ -d "$d" ]; then printf "%s\0" "$d"; fi
done
"#;

const WINDOWS_LIST: &str = r#"# klado:list
$ErrorActionPreference = 'Stop'
$out = [Console]::OpenStandardOutput()
function Emit([string] $name) {
    $b = [Text.Encoding]::UTF8.GetBytes($name + [char]0)
    $out.Write($b,0,$b.Length)
}
$path = [IO.StreamReader]::new([Console]::OpenStandardInput(),[Text.Encoding]::UTF8).ReadToEnd()
if ($path -eq '/') {
    Emit '/'
    foreach ($drive in [IO.DriveInfo]::GetDrives()) {
        if ($drive.IsReady) { Emit $drive.Name.Substring(0,2) }
    }
} else {
    $dir = [IO.DirectoryInfo]::new([IO.Path]::Combine($HOME,$path))
    Emit $dir.FullName.Replace('\','/')
    foreach ($child in $dir.EnumerateDirectories()) { Emit $child.Name }
}
"#;

// PowerShell 5 的管道会解码再编码原生进程的输出。直接复制三个字节流，先启动两个输出泵，
// 再写入 stdin，避免任一管道反压造成死锁。默认 shell 若也是 PowerShell，它会把非零退出码
// 折叠为 1，因此用固定长度尾标携带 Git 的退出码，外壳非零则表示包装器本身失败。
const WINDOWS_GIT: &str = r#"# klado:git
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$env:GIT_TERMINAL_PROMPT = '0'
$env:GCM_INTERACTIVE = 'Never'
$env:GIT_ASKPASS = $env:SSH_ASKPASS = 'false'
$env:GIT_EDITOR = $env:GIT_SEQUENCE_EDITOR = 'false'
$env:GIT_PAGER = 'cat'
$src = [Console]::OpenStandardInput()
$out = [Console]::OpenStandardOutput()
$r = [IO.BinaryReader]::new($src)
$size = $r.ReadInt32()
$bytes = $r.ReadBytes($size)
if ($bytes.Length -ne $size) { exit 1 }
$p = [Diagnostics.Process]::new()
$p.StartInfo.FileName = @(Get-Command git.exe -CommandType Application)[0].Source
$p.StartInfo.Arguments = [Text.Encoding]::UTF8.GetString($bytes)
$p.StartInfo.UseShellExecute = $false
$p.StartInfo.RedirectStandardInput = $true
$p.StartInfo.RedirectStandardOutput = $true
$p.StartInfo.RedirectStandardError = $true
if (!$p.Start()) { exit 1 }
$stdout = $p.StandardOutput.BaseStream.CopyToAsync($out)
$stderr = $p.StandardError.BaseStream.CopyToAsync([Console]::OpenStandardError())
try { $src.CopyTo($p.StandardInput.BaseStream) }
catch [IO.IOException] { $src.CopyTo([IO.Stream]::Null) }
finally { $p.StandardInput.BaseStream.Close() }
$p.WaitForExit()
$stdout.Wait()
$stderr.Wait()
$end = [Text.Encoding]::ASCII.GetBytes(('KLADO_EXIT:{0:X8}' -f $p.ExitCode))
$out.Write($end,0,$end.Length)
exit 0
"#;

fn powershell(script: &str) -> String {
    let bytes: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        STANDARD.encode(bytes)
    )
}

pub(super) fn probe(windows: bool) -> Command<'static> {
    Command {
        exec: if windows {
            powershell(WINDOWS_PROBE)
        } else {
            POSIX_PROBE.into()
        },
        header: Vec::new(),
        stdin: &[],
    }
}

pub(super) fn list(windows: bool, path: &str) -> Command<'_> {
    if windows {
        Command {
            exec: powershell(WINDOWS_LIST),
            header: Vec::new(),
            stdin: path.as_bytes(),
        }
    } else {
        Command {
            exec: format!("sh -c '{}' sh {}", POSIX_LIST, quote_posix(path)),
            header: Vec::new(),
            stdin: &[],
        }
    }
}

// 预览和批量检查复用逐段链接检查。仅查询元数据，不打开设备或 FIFO，
// 批量模式每条路径返回一个字节，避免为每个文件单独启动 shell 或 stat。
const POSIX_FILES: &str = r#"# klado:files
unset CDPATH
cd -P "$1" || exit 1
mode=$2
shift 2
regular() {
    dir=.
    rest=$1
    while [ "$rest" != "${rest#*/}" ]; do
        dir="$dir/${rest%%/*}"
        [ ! -L "$dir" ] && [ -d "$dir" ] || return 1
        rest=${rest#*/}
    done
    file="$dir/$rest"
    [ ! -L "$file" ] && [ -f "$file" ] && [ -r "$file" ]
}
if [ "$mode" = size ]; then
    regular "$1" || exit 1
    stat -c %s "./$1"
else
    for name do
        if regular "$name"; then printf 1; else printf 0; fi
    done
fi
"#;

const WINDOWS_FILES: &str = r#"# klado:files
$ErrorActionPreference = 'Stop'
$items = [IO.StreamReader]::new([Console]::OpenStandardInput(),[Text.Encoding]::UTF8).ReadToEnd().Split([char]0)
$unsafe = [IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Device
function FileLength([string] $relative) {
    if (!$relative) { return $null }
    $path = $items[0]
    $parts = $relative.Split('/')
    for ($i = 0; $i -lt $parts.Length; $i++) {
        $path = [IO.Path]::Combine($path,$parts[$i])
        $attrs = [IO.File]::GetAttributes($path)
        if ($attrs -band $unsafe) { return $null }
        $directory = [bool]($attrs -band [IO.FileAttributes]::Directory)
        if ($directory -ne ($i -lt $parts.Length - 1)) { return $null }
    }
    return [IO.FileInfo]::new($path).Length
}
for ($j = 2; $j -lt $items.Length; $j++) {
    try { $length = FileLength $items[$j] } catch { $length = $null }
    if ($items[1] -eq 'size') {
        if ($null -eq $length) { exit 1 }
        [Console]::Write($length.ToString([Globalization.CultureInfo]::InvariantCulture))
    } elseif ($null -eq $length) { [Console]::Write('0') } else { [Console]::Write('1') }
}
"#;

fn windows_component(name: &str) -> bool {
    if name.ends_with([' ', '.'])
        || name.contains(['\\', ':', '"', '<', '>', '|', '?', '*'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    // Win32 即使在扩展名前也可能把这些名称当成设备。
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn file_query(
    windows: bool,
    workdir: &str,
    paths: &[&str],
    size: bool,
) -> Option<(Command<'static>, usize)> {
    let root = directory::normalize(workdir, windows).ok()?;
    if (windows && !root.as_bytes().get(1..3).is_some_and(|s| s == b":/"))
        || (!windows && !root.starts_with('/'))
    {
        return None;
    }
    let mode = if size { "size" } else { "check" };
    let (mut exec, mut header) = if windows {
        (powershell(WINDOWS_FILES), format!("{root}\0{mode}").into_bytes())
    } else {
        (format!("sh -c '{POSIX_FILES}' sh {} {mode}", quote_posix(&root)), Vec::new())
    };
    let mut count = 0;
    for &path in paths.iter().take(512) {
        let valid = path.len() <= MAX_PATH && !path.contains('\0') && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..") && (!windows || windows_component(part))
        });
        if size && !valid {
            return None;
        }
        // 批量查询用空路径占位，设备端一定判为非文件，不能因一项无效错开其余结果。
        let path = if valid { path } else { "" };
        if windows {
            header.push(0);
            header.extend_from_slice(path.as_bytes());
        } else {
            let arg = quote_posix(path);
            if exec.len() + 1 + arg.len() > 120 * 1024 {
                break;
            }
            exec.push(' ');
            exec.push_str(&arg);
        }
        count += 1;
    }
    (count > 0).then_some((Command { exec, header, stdin: &[] }, count))
}

pub(super) fn size(windows: bool, workdir: &str, path: &str) -> Option<Command<'static>> {
    file_query(windows, workdir, &[path], true).map(|(command, _)| command)
}

pub(super) fn file_checks(windows: bool, workdir: &str, paths: &[&str]) -> Result<(Command<'static>, usize)> {
    file_query(windows, workdir, paths, false).ok_or_else(|| error(INVALID_ARGUMENT))
}

pub(super) fn parse_checks(output: &CommandOutput, count: usize) -> Result<Vec<bool>> {
    if output.status != 0 || output.stdout.len() != count {
        return Err(error(PROTOCOL));
    }
    output.stdout.iter().map(|byte| match byte {
        b'0' => Ok(false),
        b'1' => Ok(true),
        _ => Err(error(PROTOCOL)),
    }).collect()
}

pub(super) fn parse_size(output: &CommandOutput) -> Option<u64> {
    if output.status != 0 {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

// CreateProcess 接收单个字符串。CRT 在双引号前会合并反斜杠，结尾的反斜杠也要成对转义。
fn quote_windows(value: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        let count = if ch == '"' { slashes * 2 + 1 } else { slashes };
        out.extend(std::iter::repeat_n('\\', count));
        slashes = 0;
        out.push(ch);
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

pub(super) fn git<'a>(
    windows: bool,
    workdir: &str,
    args: &[&str],
    stdin: &'a [u8],
) -> Result<Command<'a>> {
    let cwd = if workdir.is_empty() {
        &[][..]
    } else {
        &["-C", workdir][..]
    };
    let mut line = String::new();
    for arg in cwd.iter().chain(args) {
        if arg.contains('\0') || arg.len() > 120 * 1024 {
            return Err(error(INVALID_ARGUMENT));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        let quoted = if windows {
            quote_windows(arg)
        } else {
            quote_posix(arg)
        };
        line.push_str(&quoted);
        if line.len() > 120 * 1024 {
            return Err(error(INVALID_ARGUMENT));
        }
    }
    if windows {
        // 为 git.exe 的绝对路径预留空间。参数和用户输入只作为二进制数据发送，
        // 不受 cmd.exe 对命令行的 8191 字符限制，也不会触发 %变量% 或 PowerShell 展开。
        if line.encode_utf16().count() > 32_000 {
            return Err(error(INVALID_ARGUMENT));
        }
        let mut header = Vec::with_capacity(4 + line.len());
        header.extend_from_slice(&(line.len() as u32).to_le_bytes());
        header.extend_from_slice(line.as_bytes());
        Ok(Command {
            exec: powershell(WINDOWS_GIT),
            header,
            stdin,
        })
    } else {
        let exec = format!(
            "GIT_TERMINAL_PROMPT=0 GCM_INTERACTIVE=Never GIT_ASKPASS=false SSH_ASKPASS=false \
             GIT_EDITOR=false GIT_SEQUENCE_EDITOR=false GIT_PAGER=cat git {line}"
        );
        Ok(Command {
            exec,
            header: Vec::new(),
            stdin,
        })
    }
}

pub(super) fn windows_result(mut output: CommandOutput) -> Result<CommandOutput> {
    const PREFIX: &[u8] = b"KLADO_EXIT:";
    let offset = output
        .stdout
        .len()
        .checked_sub(PREFIX.len() + 8)
        .ok_or_else(|| error(PROTOCOL))?;
    let status = output.stdout[offset..]
        .strip_prefix(PREFIX)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .filter(|_| output.status == 0)
        .ok_or_else(|| error(PROTOCOL))?;
    output.status = status as i32;
    output.stdout.truncate(offset);
    Ok(output)
}
