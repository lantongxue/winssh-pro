//! Windows 桌面快捷方式的应用图标同步。
//!
//! 程序 exe 内嵌的始终是经典图标。设置里选择其他样式时，除了换托盘与窗口内的
//! 标志，还要改写桌面快捷方式的 `IconLocation` 并通知 Shell，否则 Explorer 会
//! 继续显示旧图标。这里只更新目标指向当前 exe 的快捷方式，保留其名称、参数和
//! 工作目录；没有桌面快捷方式时什么也不做。
//!
//! 安装包经 [`ensure`] 在用户桌面创建入口，成功后由安装器清理旧版公共入口。
//! ICO 在个人数据目录里，即使应用以管理员身份运行也不能把这个路径写进公共桌面。

use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::os::windows::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result};
use image::ExtendedColorType;
use image::codecs::ico::{IcoEncoder, IcoFrame};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHCNE_CREATE, SHCNE_ID, SHCNE_UPDATEITEM, SHCNF_PATHW, SHChangeNotify, ShellLink,
};
use windows::core::{HSTRING, Interface as _, w};

use crate::assets;
use crate::service::ui_logo::LogoStyle;

const ICO_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];
/// 非经典款 1024px 桌面图标四边各留的透明边距，与界面里的裁切一致
/// （见 `src/ui/theme/logo.rs`）。桌面快捷方式按 848px 实心区域编码，避免
/// 切换样式后图标看起来比经典款小一圈。
const NON_CLASSIC_INSET: u32 = 88;
const DEFAULT_SHORTCUT_NAME: &str = "WinSSH Pro.lnk";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Update,
    Install,
}

/// 按全局当前选择的样式同步桌面快捷方式。
///
/// 设置页放在后台任务里调用：锁内重新读取一次全局样式，快速连续点选时，
/// 较早启动的任务也不会把较新的图标盖回去。
pub fn sync_current() -> Result<()> {
    static SYNC_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    sync(crate::service::ui_logo::global(), Mode::Update)
}

/// 仅在安装时勾选了桌面快捷方式才允许创建，保留用户自行改过的名称。
pub fn ensure(style: LogoStyle) -> Result<()> {
    sync(style, Mode::Install)
}

fn sync(style: LogoStyle, mode: Mode) -> Result<()> {
    let _com = ComGuard::new()?;
    let desktop = dirs::desktop_dir().context("拿不到当前用户桌面目录")?;
    let current_exe = std::env::current_exe()?;
    sync_shortcuts_in(&desktop, &current_exe, mode, || {
        ensure_icon_file(&crate::db::db_dir()?.join("app-icons"), style)
    })?;
    Ok(())
}

struct ComGuard(bool);

impl ComGuard {
    fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn ensure_icon_file(dir: &Path, style: LogoStyle) -> Result<PathBuf> {
    let logo = assets::logo(style);
    let path = dir.join(icon_file_name(style, logo.png));
    if fs::metadata(&path).is_ok_and(|info| info.is_file() && info.len() > 0) {
        return Ok(path);
    }

    let bytes = encode_ico(style)?;
    fs::create_dir_all(dir).with_context(|| format!("建不了桌面图标目录 {}", dir.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&bytes)?;
    temp.persist(&path)
        .map_err(std::io::Error::from)
        .with_context(|| format!("写不了桌面图标 {}", path.display()))?;
    notify_shell_item(&path, SHCNE_UPDATEITEM);
    Ok(path)
}

fn icon_file_name(style: LogoStyle, png: &[u8]) -> String {
    format!(
        "v1-{}-{:016x}.ico",
        style.as_str(),
        content_fingerprint(png)
    )
}

fn content_fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}

fn encode_ico(style: LogoStyle) -> Result<Vec<u8>> {
    let source =
        image::load_from_memory(assets::logo(style).png).context("应用图标 PNG 解码失败")?;
    let source = if style == LogoStyle::Classic {
        source
    } else {
        // 按 1024px 设计稿的比例裁掉四边的透明留白；以后换更高分辨率素材也适用。
        let inset = (source.width().min(source.height()) * NON_CLASSIC_INSET) / 1024;
        let width = source.width().saturating_sub(inset * 2).max(1);
        let height = source.height().saturating_sub(inset * 2).max(1);
        source.crop_imm(inset, inset, width, height)
    };
    let mut frames = Vec::with_capacity(ICO_SIZES.len());
    for size in ICO_SIZES {
        let resized =
            image::imageops::resize(&source, size, size, image::imageops::FilterType::Lanczos3);
        frames.push(IcoFrame::as_png(
            resized.as_raw(),
            size,
            size,
            ExtendedColorType::Rgba8,
        )?);
    }

    let mut bytes = Vec::new();
    IcoEncoder::new(&mut bytes)
        .encode_images(&frames)
        .context("生成 Windows 应用图标失败")?;
    Ok(bytes)
}

/// 只有安装或找到本程序的快捷方式才需要生成 ICO。返回实际改写的数量。
fn sync_shortcuts_in(
    directory: &Path,
    current_exe: &Path,
    mode: Mode,
    icon_file: impl FnOnce() -> Result<PathBuf>,
) -> Result<usize> {
    if mode == Mode::Install {
        fs::create_dir_all(directory)?;
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if mode == Mode::Update && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(0);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("读不了桌面目录 {}", directory.display()));
        }
    };
    let mut matches = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let Ok((link, persist)) = load_shortcut(&path) else {
            continue;
        };
        if shortcut_target(&link).is_some_and(|target| paths_match(&target, current_exe)) {
            matches.push((path, link, persist));
        }
    }

    if matches.is_empty() {
        if mode == Mode::Update {
            return Ok(0);
        }
        let path = directory.join(DEFAULT_SHORTCUT_NAME);
        let icon = icon_file()?;
        // 先另存，再以不覆盖的方式发布，保护同名文件和用户自己建的其他入口。
        let temp = tempfile::NamedTempFile::with_suffix_in(".lnk", directory)?.into_temp_path();
        create_shortcut(&temp, current_exe, &icon)?;
        // PathPersistError 持有临时快捷方式，取出 I/O 错误后立即释放临时文件。
        temp.persist_noclobber(&path)
            .map_err(std::io::Error::from)
            .with_context(|| format!("创建快捷方式失败 {}", path.display()))?;
        notify_shell_item(&path, SHCNE_CREATE);
        return Ok(1);
    }

    let icon = icon_file()?;
    let icon_wide = HSTRING::from(icon.as_os_str());
    let mut updated = 0;
    let mut failure = None;
    for (path, link, persist) in matches {
        if shortcut_icon_location(&link).is_some_and(|current| paths_match(&current, &icon)) {
            continue;
        }
        let filename = HSTRING::from(path.as_os_str());
        // SAFETY: 两个 COM 接口都在当前线程上加载，字符串在调用期间有效。
        let saved = unsafe {
            link.SetIconLocation(&icon_wide, 0)
                .and_then(|()| persist.Save(&filename, true))
        };
        if let Err(error) = saved {
            // 继续处理其他入口，但不能让安装器误以为可以移除公共快捷方式。
            failure = Some(
                anyhow::Error::new(error).context(format!("保存不了快捷方式 {}", path.display())),
            );
            continue;
        }
        notify_shell_item(&path, SHCNE_UPDATEITEM);
        updated += 1;
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(updated),
    }
}

fn load_shortcut(path: &Path) -> Result<(IShellLinkW, IPersistFile)> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    let persist: IPersistFile = link.cast()?;
    let filename = HSTRING::from(path.as_os_str());
    unsafe {
        persist.Load(&filename, STGM_READ)?;
    }
    Ok((link, persist))
}

fn create_shortcut(path: &Path, target: &Path, icon: &Path) -> Result<()> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    let target_wide = HSTRING::from(target.as_os_str());
    let icon_wide = HSTRING::from(icon.as_os_str());
    unsafe {
        link.SetPath(&target_wide)?;
        // 与安装器 RemoveDesktopShortcut 的归属检查对应，只标记新建的入口。
        link.SetDescription(w!("WinSSH Pro"))?;
        if let Some(workdir) = target.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))?;
        }
        link.SetIconLocation(&icon_wide, 0)?;
    }
    let persist: IPersistFile = link.cast()?;
    let filename = HSTRING::from(path.as_os_str());
    unsafe {
        persist.Save(&filename, true)?;
    }
    Ok(())
}

fn shortcut_target(link: &IShellLinkW) -> Option<PathBuf> {
    let mut buffer = vec![0_u16; 32_768];
    unsafe {
        // flags 传 0：让 Shell 展开目标路径里的环境变量，只用于和当前 exe 比较；
        // 保存快捷方式时不会改目标本身。
        link.GetPath(&mut buffer, std::ptr::null_mut(), 0).ok()?;
    }
    path_from_wide(&buffer)
}

fn shortcut_icon_location(link: &IShellLinkW) -> Option<PathBuf> {
    let mut buffer = vec![0_u16; 32_768];
    let mut index = 0;
    unsafe {
        link.GetIconLocation(&mut buffer, &mut index).ok()?;
    }
    // 每个 ICO 都只有一组图标。即使路径相同，非零索引也要修正。
    if index != 0 {
        return None;
    }
    path_from_wide(&buffer)
}

fn path_from_wide(buffer: &[u16]) -> Option<PathBuf> {
    let len = buffer.iter().position(|unit| *unit == 0)?;
    (len > 0).then(|| PathBuf::from(OsString::from_wide(&buffer[..len])))
}

fn paths_match(left: &Path, right: &Path) -> bool {
    // Shell 返回的是完整路径。不要为比较而逐个打开其他快捷方式的目标（可能在网络盘）。
    let left = HSTRING::from(left.as_os_str());
    let right = HSTRING::from(right.as_os_str());
    // SAFETY: 两个 UTF-16 缓冲区在比较期间均有效，沿用 Windows 的大小写规则。
    unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
}

fn notify_shell_item(path: &Path, event: SHCNE_ID) {
    let wide = HSTRING::from(path.as_os_str());
    // 只通知有变化的项目。文件关联没有变，无需让整个桌面的图标缓存失效。
    unsafe {
        SHChangeNotify(event, SHCNF_PATHW, Some(wide.as_ptr().cast()), None);
    }
}

#[cfg(test)]
#[path = "tests/desktop_shortcut.rs"]
mod tests;
