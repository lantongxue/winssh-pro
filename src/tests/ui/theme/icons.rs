    use super::{AppIcon, LogoStyle, OsIcon};
    use crate::assets::Assets;
    use gpui_kit::AssetSource as _;
    use gpui_kit::component::IconNamed as _;

    /// 图标的路径写在这个文件里，字节内嵌在 `crate::assets` 里，两处对不上
    /// 就是画一片空白 —— 编译器不管，界面上也不报错，只是那一格没了。
    #[test]
    fn every_icon_path_resolves_to_bytes() {
        let paths = [
            AppIcon::Activity.path(),
            AppIcon::AlertTriangle.path(),
            AppIcon::Archive.path(),
            AppIcon::Bookmark.path(),
            AppIcon::Cable.path(),
            AppIcon::Columns2.path(),
            AppIcon::Rows2.path(),
            AppIcon::Grid2x2.path(),
            AppIcon::Square.path(),
            AppIcon::CodeXml.path(),
            AppIcon::Database.path(),
            AppIcon::Download.path(),
            AppIcon::FileCode.path(),
            AppIcon::FilePlus.path(),
            AppIcon::FolderPlus.path(),
            AppIcon::FolderSync.path(),
            AppIcon::Gauge.path(),
            AppIcon::History.path(),
            AppIcon::Home.path(),
            AppIcon::Key.path(),
            AppIcon::KeyRound.path(),
            AppIcon::Keyboard.path(),
            AppIcon::Laptop.path(),
            AppIcon::Monitor.path(),
            AppIcon::Pencil.path(),
            AppIcon::Plug.path(),
            AppIcon::RefreshCw.path(),
            AppIcon::Server.path(),
            AppIcon::ShieldCheck.path(),
            AppIcon::Sparkles.path(),
            AppIcon::Squircle.path(),
            AppIcon::Terminal.path(),
            AppIcon::Trash.path(),
            AppIcon::TvMinimal.path(),
            AppIcon::Upload.path(),
            AppIcon::ExternalLink.path(),
            AppIcon::Layers.path(),
            AppIcon::Maximize2.path(),
            AppIcon::Minimize2.path(),
            AppIcon::Radio.path(),
            AppIcon::RadioOff.path(),
            AppIcon::Ungroup.path(),
            AppIcon::Zap.path(),
            AppIcon::Radar.path(),
            AppIcon::Bell.path(),
            AppIcon::List.path(),
            AppIcon::Logo.path(),
            OsIcon::AlmaLinux.path(),
            OsIcon::Alpine.path(),
            OsIcon::Arch.path(),
            OsIcon::CentOs.path(),
            OsIcon::Debian.path(),
            OsIcon::Deepin.path(),
            OsIcon::Fedora.path(),
            OsIcon::Gentoo.path(),
            OsIcon::Kali.path(),
            OsIcon::MacOs.path(),
            OsIcon::Manjaro.path(),
            OsIcon::Mint.path(),
            OsIcon::NixOs.path(),
            OsIcon::OpenSuse.path(),
            OsIcon::RedHat.path(),
            OsIcon::Rocky.path(),
            OsIcon::Ubuntu.path(),
            OsIcon::Windows.path(),
            OsIcon::Linux.path(),
        ];

        let marks = LogoStyle::ALL.map(|style| AppIcon::LogoSlim(style).path());
        for path in paths.into_iter().chain(marks) {
            let bytes = Assets
                .load(&path)
                .unwrap_or_else(|error| panic!("{path} 读不出来：{error}"))
                .unwrap_or_else(|| panic!("{path} 没有登记进 crate::assets::OWNED"));
            assert!(
                bytes.starts_with(b"<svg"),
                "{path} 不像一个 svg：{:?}",
                &bytes[..bytes.len().min(16)]
            );
        }
    }

    #[test]
    fn platform_marks_match_versions_and_legacy_spellings() {
        // 现在表单里那十八档。
        assert_eq!(OsIcon::from_platform("Ubuntu"), OsIcon::Ubuntu);
        assert_eq!(OsIcon::from_platform("macOS"), OsIcon::MacOs);
        assert_eq!(OsIcon::from_platform("Windows"), OsIcon::Windows);
        // 改名前的老写法仍要认得，老库里存的就是它。
        assert_eq!(OsIcon::from_platform("Windows OpenSSH"), OsIcon::Windows);
        assert_eq!(OsIcon::from_platform("Fedora 41"), OsIcon::Fedora);
        assert_eq!(OsIcon::from_platform("openSUSE Leap 15.6"), OsIcon::OpenSuse);
        assert_eq!(OsIcon::from_platform("SUSE Linux Enterprise"), OsIcon::OpenSuse);
        assert_eq!(OsIcon::from_platform("AlmaLinux 9"), OsIcon::AlmaLinux);
        assert_eq!(OsIcon::from_platform("Kali"), OsIcon::Kali);
        assert_eq!(OsIcon::from_platform("Linux Mint 22"), OsIcon::Mint);
        assert_eq!(OsIcon::from_platform("Manjaro"), OsIcon::Manjaro);
        assert_eq!(OsIcon::from_platform("Gentoo"), OsIcon::Gentoo);
        assert_eq!(OsIcon::from_platform("NixOS 24.11"), OsIcon::NixOs);
        assert_eq!(OsIcon::from_platform("Deepin 23"), OsIcon::Deepin);
        // 带版本号，以及老库里一格写好几家的写法 —— 认头一个。
        assert_eq!(OsIcon::from_platform("Ubuntu 24.04"), OsIcon::Ubuntu);
        assert_eq!(
            OsIcon::from_platform("CentOS / RedHat / Rocky"),
            OsIcon::CentOs
        );
        assert_eq!(OsIcon::from_platform("macOS Darwin"), OsIcon::MacOs);
        // 认不出来的落到 Tux，不是空白。
        assert_eq!(OsIcon::from_platform(""), OsIcon::Linux);
        assert_eq!(OsIcon::from_platform("FreeBSD 14"), OsIcon::Linux);
    }
