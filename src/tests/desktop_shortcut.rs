use super::*;

#[test]
fn every_logo_style_encodes_a_distinct_multiresolution_ico() {
    let mut encoded = std::collections::HashSet::new();
    for style in LogoStyle::ALL {
        let bytes = encode_ico(style).unwrap();
        assert_eq!(&bytes[..4], &[0, 0, 1, 0], "ICO 文件头");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 6);
        for (index, size) in ICO_SIZES.iter().enumerate() {
            let entry = 6 + index * 16;
            let packed_size = if *size == 256 { 0 } else { *size as u8 };
            assert_eq!(bytes[entry], packed_size);
            assert_eq!(bytes[entry + 1], packed_size);
        }
        assert!(encoded.insert(bytes), "{style:?} 生成了重复图标");
    }
}

#[test]
fn generated_icon_names_track_style_and_content() {
    let classic = assets::logo(LogoStyle::Classic).png;
    let porcelain = assets::logo(LogoStyle::Porcelain).png;
    assert_eq!(
        icon_file_name(LogoStyle::Classic, classic),
        icon_file_name(LogoStyle::Classic, classic)
    );
    assert_ne!(
        icon_file_name(LogoStyle::Classic, classic),
        icon_file_name(LogoStyle::Porcelain, classic)
    );
    assert_ne!(
        icon_file_name(LogoStyle::Classic, classic),
        icon_file_name(LogoStyle::Classic, porcelain)
    );
}

#[test]
fn shortcut_targets_match_executable_paths_case_insensitively() {
    assert!(paths_match(
        Path::new(r"C:\Program Files\WinSSH Pro\winssh-pro.exe"),
        Path::new(r"c:\program files\winssh pro\WINSSH-PRO.EXE")
    ));
    assert!(paths_match(
        Path::new(r"C:\Üser\应用\winssh-pro.exe"),
        Path::new(r"c:\üser\应用\WinSSH-Pro.exe")
    ));
    assert!(!paths_match(
        Path::new(r"C:\Program Files\WinSSH Pro\winssh-pro.exe"),
        Path::new(r"C:\Tools\WinSSH Pro\winssh-pro.exe")
    ));
}

#[test]
fn switching_styles_changes_the_icon_reported_by_windows_shell() {
    use windows::Win32::UI::Shell::{
        ExtractIconExW, SHFILEINFOW, SHGFI_ICONLOCATION, SHGetFileInfoW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let exe = std::env::current_exe().unwrap();
    let path = dir.join("我的 SSH.LNK");
    let icons = dir.join("图标 cache");
    create_test_shortcut(&path, &exe);

    // 此前托盘已经变了，Explorer 仍从 exe 取经典款。逐次向 Shell 查询同一条
    // 快捷方式，最后再切回已缓存过的经典款，避免只验证内存里的 COM 对象。
    for style in LogoStyle::ALL.into_iter().chain([LogoStyle::Classic]) {
        let updated =
            sync_shortcuts_in(dir, &exe, Mode::Update, || ensure_icon_file(&icons, style));
        assert_eq!(updated.unwrap(), 1);
        let mut info = SHFILEINFOW::default();
        let result = unsafe {
            SHGetFileInfoW(
                &HSTRING::from(path.as_os_str()),
                Default::default(),
                Some(&mut info),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICONLOCATION,
            )
        };
        assert_ne!(result, 0);
        let reported = path_from_wide(&info.szDisplayName).unwrap();
        assert_eq!(info.iIcon, 0);
        assert_eq!(
            reported,
            icons.join(icon_file_name(style, assets::logo(style).png))
        );
        let mut icon = HICON::default();
        unsafe {
            let count = ExtractIconExW(
                &HSTRING::from(reported.as_os_str()),
                info.iIcon,
                Some(&mut icon),
                None,
                1,
            );
            assert_eq!(count, 1, "Windows 应能加载 {style:?} 的图标");
            DestroyIcon(icon).unwrap();
        }
    }
}

#[test]
fn same_icon_file_with_wrong_index_is_repaired() {
    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let current = std::env::current_exe().unwrap();
    let path = dir.join(DEFAULT_SHORTCUT_NAME);
    let icon = dir.join("echo.ico");
    create_test_shortcut(&path, &current);
    let (link, persist) = load_shortcut(&path).unwrap();
    unsafe {
        link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 2)
            .unwrap();
        persist
            .Save(&HSTRING::from(path.as_os_str()), true)
            .unwrap();
    }
    let updated = sync_shortcuts_in(dir, &current, Mode::Update, || Ok(icon.clone())).unwrap();
    assert_eq!(updated, 1);
    let (link, _) = load_shortcut(&path).unwrap();
    assert_eq!(shortcut_icon_location(&link), Some(icon));
}

#[test]
fn updates_preserve_arguments_working_directory_and_other_shortcuts() {
    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path();
    let current = std::env::current_exe().unwrap();
    let matching = directory.join(DEFAULT_SHORTCUT_NAME);
    let other = directory.join("Other.lnk");
    create_test_shortcut(&matching, &current);
    create_test_shortcut(&other, Path::new(r"C:\Windows\notepad.exe"));
    let other_before = fs::read(&other).unwrap();
    let (link, persist) = load_shortcut(&matching).unwrap();
    unsafe {
        link.SetArguments(w!("--sample \"中文 路径\"")).unwrap();
        link.SetWorkingDirectory(&HSTRING::from(directory.as_os_str()))
            .unwrap();
        persist
            .Save(&HSTRING::from(matching.as_os_str()), true)
            .unwrap();
    }

    let icon = directory.join("porcelain.ico");
    let update = || sync_shortcuts_in(directory, &current, Mode::Update, || Ok(icon.clone()));
    assert_eq!(update().unwrap(), 1);
    let (link, _) = load_shortcut(&matching).unwrap();
    assert_eq!(shortcut_target(&link).as_deref(), Some(current.as_path()));
    assert_eq!(
        shortcut_icon_location(&link).as_deref(),
        Some(icon.as_path())
    );
    let mut args = [0; 256];
    let mut workdir = [0; 1024];
    unsafe {
        link.GetArguments(&mut args).unwrap();
        link.GetWorkingDirectory(&mut workdir).unwrap();
    }
    assert_eq!(
        String::from_utf16_lossy(args.split(|c| *c == 0).next().unwrap()),
        "--sample \"中文 路径\""
    );
    assert_eq!(path_from_wide(&workdir).as_deref(), Some(directory));
    assert_eq!(fs::read(&other).unwrap(), other_before);
    assert_eq!(update().unwrap(), 0, "启动时路径和索引都相同就不重写");
}

#[test]
fn normal_sync_does_not_recreate_a_deleted_shortcut_or_generate_unused_icons() {
    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let current = std::env::current_exe().unwrap();
    let updated = sync_shortcuts_in(temp.path(), &current, Mode::Update, || {
        panic!("没有匹配的入口时不应编码 ICO")
    });
    assert_eq!(updated.unwrap(), 0);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}

#[test]
fn install_creates_one_shortcut_with_the_uninstaller_marker() {
    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path();
    let current = std::env::current_exe().unwrap();
    let icon = directory.join("echo.ico");
    let install = || sync_shortcuts_in(directory, &current, Mode::Install, || Ok(icon.clone()));
    assert_eq!(install().unwrap(), 1);
    let created = directory.join(DEFAULT_SHORTCUT_NAME);
    let (link, _) = load_shortcut(&created).unwrap();
    assert_eq!(shortcut_target(&link).as_deref(), Some(current.as_path()));
    assert_eq!(
        shortcut_icon_location(&link).as_deref(),
        Some(icon.as_path())
    );
    let mut text = [0; 128];
    unsafe { link.GetDescription(&mut text).unwrap() };
    assert_eq!(
        String::from_utf16_lossy(text.split(|c| *c == 0).next().unwrap()),
        "WinSSH Pro"
    );
    assert_eq!(install().unwrap(), 0);
    assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
}

#[test]
fn install_updates_custom_named_shortcut_without_claiming_ownership() {
    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path();
    let current = std::env::current_exe().unwrap();
    let custom = directory.join("My SSH.lnk");
    create_test_shortcut(&custom, &current);

    let icon = directory.join("prompt.ico");
    sync_shortcuts_in(directory, &current, Mode::Install, || Ok(icon.clone())).unwrap();
    let (link, _) = load_shortcut(&custom).unwrap();
    assert_eq!(
        shortcut_icon_location(&link).as_deref(),
        Some(icon.as_path())
    );
    let mut text = [0; 128];
    unsafe { link.GetDescription(&mut text).unwrap() };
    assert_eq!(text[0], 0);
    assert!(!directory.join(DEFAULT_SHORTCUT_NAME).exists());
}

#[test]
fn install_refuses_to_overwrite_an_unrelated_file_with_the_same_name() {
    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let current = std::env::current_exe().unwrap();
    let conflict = dir.join(DEFAULT_SHORTCUT_NAME);
    create_test_shortcut(&conflict, Path::new(r"C:\Windows\notepad.exe"));
    let original = fs::read(&conflict).unwrap();
    let result = sync_shortcuts_in(dir, &current, Mode::Install, || Ok(dir.join("classic.ico")));
    assert!(result.is_err());
    assert_eq!(fs::read(&conflict).unwrap(), original);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn install_reports_save_failure_so_the_public_shortcut_survives() {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let _com = ComGuard::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let current = std::env::current_exe().unwrap();
    let locked = dir.join("locked.lnk");
    create_test_shortcut(&locked, &current);
    let _read_lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&locked)
        .unwrap();

    // 命中快捷方式不代表保存成功，否则升级时可能误删仅有的可用入口。
    let result = sync_shortcuts_in(dir, &current, Mode::Install, || Ok(dir.join("echo.ico")));
    assert!(result.is_err());
    assert!(!dir.join(DEFAULT_SHORTCUT_NAME).exists());
}

fn create_test_shortcut(path: &Path, target: &Path) {
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
    let target = HSTRING::from(target.as_os_str());
    unsafe {
        link.SetPath(&target).unwrap();
    }
    let persist: IPersistFile = link.cast().unwrap();
    let filename = HSTRING::from(path.as_os_str());
    unsafe {
        persist.Save(&filename, true).unwrap();
    }
}
