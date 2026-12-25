use super::*;
use windows_sys::Win32::System::Registry::RegDeleteTreeW;

const A: &str = r"C:\Program Files\甲\klado.exe";
const B: &str = r"D:\Klado Portable\klado.exe";
const DIRECTORY: &str = r"Directory\shell\Klado";
const BACKGROUND: &str = r"Directory\Background\shell\Klado";

// 每个测试独占随机根键，不经过生产入口，也不发送 Explorer 通知。
struct Sandbox(String);

impl Sandbox {
    fn new() -> Self {
        Self(format!(
            r"Software\Klado.ExplorerTest.{:016x}",
            getrandom::u64().unwrap()
        ))
    }

    fn apply(&self, exe: &str, action: Action<'_>) -> (bool, bool) {
        update(&self.0, Path::new(exe), action).unwrap()
    }

    fn read(&self, key: &str, name: &str) -> Option<String> {
        Transaction::new()
            .unwrap()
            .read(&format!(r"{}\{key}", self.0), name)
            .unwrap()
    }

    fn write(&self, key: &str, value: &str) {
        let tx = Transaction::new().unwrap();
        tx.write(&format!(r"{}\{key}", self.0), "", value).unwrap();
        tx.commit().unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
    }
}

#[test]
fn manual_takeover_blocks_stale_refresh_disable_and_relocation() {
    let menu = Sandbox::new();
    assert_eq!(menu.apply(A, Action::Check), (false, false));
    assert_eq!(menu.apply(A, Action::Refresh("A")), (false, false));
    assert_eq!(menu.apply(A, Action::Enable("A")), (true, true));
    assert_eq!(menu.apply(A, Action::Check), (true, false));
    assert_eq!(menu.apply(B, Action::Enable("B")), (true, true));
    assert_eq!(menu.apply(A, Action::Check), (false, false));
    assert_eq!(menu.apply(A, Action::Refresh("旧副本")), (false, false));
    assert_eq!(menu.apply(A, Action::Disable), (false, false));
    assert_eq!(menu.apply(A, Action::Relocate(Path::new(A))), (false, false));
    assert_eq!(menu.apply(B, Action::Check), (true, false));
    for key in [DIRECTORY, BACKGROUND] {
        assert_eq!(menu.read(key, "").as_deref(), Some("B"));
        assert_eq!(menu.read(key, "Icon").unwrap(), format!(r#""{B}",0"#));
    }
    assert_eq!(menu.apply(B, Action::Disable), (false, true));
    assert_eq!(menu.apply(B, Action::Disable), (false, false));
    for key in [DIRECTORY, BACKGROUND] {
        assert_eq!(menu.read(key, "Icon"), None);
        assert_eq!(menu.read(&format!(r"{key}\command"), ""), None);
    }
}

#[test]
fn mixed_owners_cannot_refresh_or_relocate_and_only_remove_their_own_entry() {
    let menu = Sandbox::new();
    menu.apply(A, Action::Enable("A"));
    let background = format!(r"{BACKGROUND}\command");
    menu.write(&background, &command(B, "%V"));
    assert_eq!(menu.apply(A, Action::Check), (false, false));
    assert_eq!(menu.apply(B, Action::Check), (false, false));
    assert_eq!(menu.apply(A, Action::Refresh("新标签")), (false, false));
    assert_eq!(menu.apply(A, Action::Relocate(Path::new(B))), (false, false));
    assert_eq!(menu.read(DIRECTORY, "").as_deref(), Some("A"));
    assert_eq!(menu.apply(A, Action::Disable), (false, true));
    assert_eq!(menu.read(DIRECTORY, ""), None);
    assert_eq!(menu.read(&background, ""), Some(command(B, "%V")));
}

#[test]
fn failed_background_refresh_restores_the_original_directory_label() {
    use windows_sys::Win32::System::Registry::{REG_DWORD, RegSetKeyValueW};

    let menu = Sandbox::new();
    menu.apply(A, Action::Enable("原标签"));
    // 第二项的标签类型异常，读取时报错。第一项已经写入的新标签必须一起回滚。
    let path = wide(&format!(r"{}\{BACKGROUND}", menu.0));
    let invalid = 1u32;
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            null(),
            REG_DWORD,
            (&invalid as *const u32).cast(),
            std::mem::size_of_val(&invalid) as u32,
        )
    })
    .unwrap();
    assert!(update(&menu.0, Path::new(A), Action::Refresh("新标签")).is_err());
    assert_eq!(menu.read(DIRECTORY, "").as_deref(), Some("原标签"));
    assert_eq!(menu.apply(A, Action::Check), (true, false));
}

#[test]
fn failed_second_delete_rolls_back_both_entries() {
    let menu = Sandbox::new();
    menu.apply(A, Action::Enable("原标签"));
    // 非空子树不能用 RegDeleteKeyTransactedW 删除，故障发生在两条命令都已删除之后。
    menu.write(&format!(r"{BACKGROUND}\Extra"), "keep");
    assert!(update(&menu.0, Path::new(A), Action::Disable).is_err());
    assert_eq!(menu.apply(A, Action::Check), (true, false));
    for key in [DIRECTORY, BACKGROUND] {
        assert_eq!(menu.read(key, "").as_deref(), Some("原标签"));
        assert_eq!(menu.read(key, "Icon").unwrap(), format!(r#""{A}",0"#));
    }
}

#[test]
fn refresh_then_relocate_preserves_labels_and_updates_quoted_commands_and_icons() {
    let menu = Sandbox::new();
    menu.apply(A, Action::Enable("Open"));
    assert_eq!(menu.apply(A, Action::Refresh("打开")), (true, true));
    assert_eq!(menu.apply(A, Action::Refresh("打开")), (true, false));
    assert_eq!(
        menu.read(&format!(r"{DIRECTORY}\command"), "").unwrap(),
        r#""C:\Program Files\甲\klado.exe" --open-directory "%1\.""#
    );
    assert_eq!(
        menu.read(&format!(r"{BACKGROUND}\command"), "").unwrap(),
        r#""C:\Program Files\甲\klado.exe" --open-directory "%V\.""#
    );
    menu.write(BACKGROUND, "保留背景标签");
    menu.apply(
        r"\\?\C:\Program Files\甲\klado.exe",
        Action::Relocate(Path::new(B)),
    );
    assert_eq!(menu.apply(A, Action::Check), (false, false));
    assert_eq!(menu.apply(B, Action::Check), (true, false));
    assert_eq!(menu.read(DIRECTORY, "").as_deref(), Some("打开"));
    assert_eq!(menu.read(BACKGROUND, "").as_deref(), Some("保留背景标签"));
    for key in [DIRECTORY, BACKGROUND] {
        assert_eq!(menu.read(key, "Icon").unwrap(), format!(r#""{B}",0"#));
    }
}

#[test]
fn handles_unc_paths_and_rejects_ambiguous_executables() {
    assert_eq!(
        exe_path(Path::new(r"\\?\UNC\host\share\目录\klado.exe")).unwrap(),
        r"\\host\share\目录\klado.exe"
    );
    for path in ["klado.exe", r#"C:\bad"path\klado.exe"#, "C:\\bad\0path.exe"] {
        assert_eq!(
            exe_path(Path::new(path)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
