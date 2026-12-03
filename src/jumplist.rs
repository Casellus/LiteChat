//! Taskbar Jump List: the menu shown when right-clicking LiteChat on the taskbar.
//!
//! Same layout as the official WhatsApp app: the first chats (with their
//! photo) followed by "New chat" and "New call", all in the "Tasks" section.
//!
//! The official app (`WhatsApp.Root.dll`, `JumpListManager`) fills the WinRT
//! `Windows.UI.StartScreen.JumpList` with `JumpListItem.CreateWithArguments`
//! items ("newchat", "newcall", one per top contact) and handles the
//! arguments on activation. That API needs package identity, which LiteChat
//! does not have, so the same list is built with the Win32
//! `ICustomDestinationList` API. Each entry is a shortcut that runs
//! `litechat.exe --jump=...`; the running instance receives the argument and
//! performs the action inside WhatsApp Web (see `jumplist.js`).

use std::path::{Path, PathBuf};

use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::{COLORREF, E_FAIL, ERROR_SUCCESS, RECT},
        Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
            GdiFlush, GetTextFaceW, SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY,
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
            DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HDC,
            OUT_DEFAULT_PRECIS, TRANSPARENT,
        },
        Storage::EnhancedStorage::PKEY_Title,
        System::{
            Com::{
                CoCreateInstance, CLSCTX_INPROC_SERVER,
                StructuredStorage::{PropVariantClear, PROPVARIANT},
            },
            Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
            Variant::VT_LPWSTR,
        },
        UI::Shell::{
            Common::{IObjectArray, IObjectCollection},
            DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW,
            PropertiesSystem::IPropertyStore,
            SHStrDupW, ShellLink,
        },
    },
};
use windows_core::Interface;

use crate::toast::AUMID;

/// Page script: reports the chat list and runs the Jump List actions.
pub const SCRIPT: &str = include_str!("jumplist.js");

const ARG_PREFIX: &str = "--jump=";
/// Same number of contacts as the official app shows.
const MAX_CHATS: usize = 5;
/// Avatar and task icon size in pixels (the Jump List draws them at 16-32 px).
const ICON: usize = 32;

/// Segoe Fluent Icons / Segoe MDL2 Assets glyphs for the task icons.
const GLYPH_COMPOSE: u16 = 0xE932;
const GLYPH_PHONE: u16 = 0xE717;
const GLYPH_ADD: u16 = 0xE710;

// ---------------------------------------------------------------------------
// Actions (command-line arguments of the Jump List shortcuts)
// ---------------------------------------------------------------------------

pub enum Action {
    /// Open a chat, by its title (UTF-8, hex-encoded so it survives the command line).
    Chat(String),
    NewChat,
    NewCall,
}

impl Action {
    /// Finds a `--jump=...` argument.
    pub fn from_args<S: AsRef<str>>(args: &[S]) -> Option<Self> {
        args.iter().find_map(|a| Self::parse(a.as_ref().strip_prefix(ARG_PREFIX)?))
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "newchat" => Some(Self::NewChat),
            "newcall" => Some(Self::NewCall),
            _ => {
                let h = value.strip_prefix("chat:")?;
                (!h.is_empty() && h.len() % 2 == 0 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| Self::Chat(h.to_ascii_lowercase()))
            }
        }
    }

    fn arg(&self) -> String {
        match self {
            Self::Chat(h) => format!("{ARG_PREFIX}chat:{h}"),
            Self::NewChat => format!("{ARG_PREFIX}newchat"),
            Self::NewCall => format!("{ARG_PREFIX}newcall"),
        }
    }

    /// Script that performs the action in WhatsApp Web (only hex digits are interpolated).
    pub fn script(&self) -> String {
        let (kind, arg) = match self {
            Self::Chat(h) => ("chat", h.as_str()),
            Self::NewChat => ("newchat", ""),
            Self::NewCall => ("newcall", ""),
        };
        format!("window.__litechatJump && window.__litechatJump.run('{kind}', '{arg}')")
    }
}

// ---------------------------------------------------------------------------
// Jump List
// ---------------------------------------------------------------------------

struct Chat {
    title: String,
    name_hex: String,
    rgba: Option<Vec<u8>>,
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Parses the page report: one `<name hex>\t<RGBA hex>` line per chat.
fn parse_chats(body: &str) -> Vec<Chat> {
    body.lines()
        .filter_map(|line| {
            let (name_hex, px) = line.split_once('\t').unwrap_or((line, ""));
            // Long names would not fit in the shortcut arguments.
            if name_hex.len() > 1000 {
                return None;
            }
            let name = String::from_utf8(unhex(name_hex)?).ok()?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            let title: String = if name.chars().count() > 60 {
                name.chars().take(59).chain(Some('…')).collect()
            } else {
                name.to_string()
            };
            Some(Chat {
                title,
                name_hex: name_hex.to_ascii_lowercase(),
                rgba: unhex(px).filter(|p| p.len() == ICON * ICON * 4),
            })
        })
        .take(MAX_CHATS)
        .collect()
}

pub struct JumpList {
    dir: PathBuf,
    last: String,
}

impl JumpList {
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("jumplist"), last: String::new() }
    }

    /// Rebuilds the Jump List from the page report, if anything changed.
    pub fn update(&mut self, report: &str) {
        let dark = system_dark_theme();
        let signature = format!("{dark}\n{report}");
        if signature == self.last {
            return;
        }
        if self.commit(&parse_chats(report), dark).is_ok() {
            self.last = signature;
        }
    }

    fn commit(&self, chats: &[Chat], dark: bool) -> windows::core::Result<()> {
        let _ = std::fs::create_dir_all(&self.dir);
        let exe = std::env::current_exe().map_err(|_| windows::core::Error::from(E_FAIL))?;
        let exe = exe.to_string_lossy().into_owned();

        // Icons follow the taskbar theme (white on dark, dark on light).
        let (theme, color) = if dark { ("dark", [255, 255, 255]) } else { ("light", [32, 32, 32]) };
        let new_chat_icon = self.icon_file(&format!("newchat-{theme}.ico"), || {
            render_glyphs(&[Glyph { ch: GLYPH_COMPOSE, size: 24, rect: (0, 0, 32, 32), erase: false }], color)
        });
        let new_call_icon = self.icon_file(&format!("newcall-{theme}.ico"), || {
            render_glyphs(
                &[
                    Glyph { ch: GLYPH_PHONE, size: 22, rect: (0, 6, 26, 32), erase: false },
                    Glyph { ch: GLYPH_ADD, size: 13, rect: (18, 0, 32, 14), erase: true },
                    Glyph { ch: GLYPH_ADD, size: 13, rect: (18, 0, 32, 14), erase: false },
                ],
                color,
            )
        });

        let mut keep = vec![new_chat_icon.clone(), new_call_icon.clone()];
        unsafe {
            let list: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
            list.SetAppID(&HSTRING::from(AUMID))?;
            let mut slots = 0u32;
            let _removed: IObjectArray = list.BeginList(&mut slots)?;
            let items: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
            for chat in chats {
                let icon = match &chat.rgba {
                    Some(px) => {
                        let path = self.icon_file(&format!("chat-{:016x}.ico", fnv1a(px)), || Some(px.clone()));
                        keep.push(path.clone());
                        (path, 0)
                    }
                    None => (exe.clone(), 0),
                };
                let action = Action::Chat(chat.name_hex.clone());
                items.AddObject(&shell_link(&exe, &action.arg(), &chat.title, &icon)?)?;
            }
            items.AddObject(&shell_link(&exe, &Action::NewChat.arg(), "New chat", &(new_chat_icon, 0))?)?;
            items.AddObject(&shell_link(&exe, &Action::NewCall.arg(), "New call", &(new_call_icon, 0))?)?;
            list.AddUserTasks(&items)?;
            list.CommitList()?;
        }

        // Remove avatars no longer used.
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let path = entry.path().to_string_lossy().into_owned();
                if path.ends_with(".ico") && !keep.contains(&path) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    }

    /// Path of a cached .ico in the Jump List folder, written on first use.
    /// File names change with the content, because Windows caches icons by path.
    fn icon_file(&self, name: &str, rgba: impl FnOnce() -> Option<Vec<u8>>) -> String {
        let path = self.dir.join(name);
        if !path.exists() {
            if let Some(px) = rgba() {
                let _ = std::fs::write(&path, ico_from_rgba(&px, ICON));
            }
        }
        path.to_string_lossy().into_owned()
    }
}

/// A shortcut to `litechat.exe <args>` shown as `title` in the Jump List.
unsafe fn shell_link(exe: &str, args: &str, title: &str, icon: &(String, i32)) -> windows::core::Result<IShellLinkW> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetArguments(&HSTRING::from(args))?;
        link.SetIconLocation(&HSTRING::from(icon.0.as_str()), icon.1)?;
        link.SetDescription(&HSTRING::from(title))?;
        // Jump List tasks take their label from System.Title.
        let store: IPropertyStore = link.cast()?;
        let mut value = PROPVARIANT::default();
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = SHStrDupW(&HSTRING::from(title))?;
        let result = store.SetValue(&PKEY_Title, &value).and_then(|_| store.Commit());
        let _ = PropVariantClear(&mut value);
        result?;
        Ok(link)
    }
}

/// True if the taskbar and its menus use the dark theme.
fn system_dark_theme() -> bool {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    } == ERROR_SUCCESS;
    !found || value == 0
}

fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

/// Single-image .ico (32-bit BGRA bitmap with alpha) from top-down RGBA pixels.
fn ico_from_rgba(rgba: &[u8], size: usize) -> Vec<u8> {
    let mask_row = size.div_ceil(32) * 4;
    let xor_len = size * size * 4;
    let and_len = mask_row * size;
    let image_len = 40 + xor_len + and_len;
    let mut v = Vec::with_capacity(22 + image_len);
    // ICONDIR + ICONDIRENTRY
    v.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    v.extend_from_slice(&[(size % 256) as u8, (size % 256) as u8, 0, 0]);
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&(image_len as u32).to_le_bytes());
    v.extend_from_slice(&22u32.to_le_bytes());
    // BITMAPINFOHEADER (height covers the color and mask bitmaps)
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(size as i32).to_le_bytes());
    v.extend_from_slice(&(2 * size as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
    v.extend_from_slice(&[0; 16]);
    // Pixels, bottom-up BGRA
    for y in (0..size).rev() {
        for x in 0..size {
            let p = &rgba[(y * size + x) * 4..][..4];
            v.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    // AND mask unused: transparency comes from the alpha channel.
    v.resize(v.len() + and_len, 0);
    v
}

struct Glyph {
    ch: u16,
    size: i32,
    /// left, top, right, bottom
    rect: (i32, i32, i32, i32),
    /// Clear a margin around the glyph instead of drawing it.
    erase: bool,
}

/// Icon font available on this system (Windows 11 or Windows 10).
unsafe fn icon_font(dc: HDC) -> PCWSTR {
    unsafe {
        let font = CreateFontW(
            -16, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe Fluent Icons"),
        );
        let old = SelectObject(dc, font.into());
        let mut face = [0u16; 32];
        let len = GetTextFaceW(dc, Some(&mut face)).max(1) as usize - 1;
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
        if String::from_utf16_lossy(&face[..len.min(face.len())]) == "Segoe Fluent Icons" {
            w!("Segoe Fluent Icons")
        } else {
            w!("Segoe MDL2 Assets")
        }
    }
}

/// Draws icon-font glyphs with GDI and returns RGBA pixels in the given color.
fn render_glyphs(glyphs: &[Glyph], rgb: [u8; 3]) -> Option<Vec<u8>> {
    const S: i32 = ICON as i32;
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: S,
                biHeight: -S, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old_bitmap = SelectObject(dc, bitmap.into());
        SetBkMode(dc, TRANSPARENT);
        let face = icon_font(dc);
        // White glyphs on black; the brightness becomes the alpha channel.
        for g in glyphs {
            let font = CreateFontW(
                -g.size, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, face,
            );
            let old_font = SelectObject(dc, font.into());
            let offsets: &[(i32, i32)] = if g.erase {
                &[(-2, 0), (2, 0), (0, -2), (0, 2), (-1, -1), (1, -1), (-1, 1), (1, 1)]
            } else {
                &[(0, 0)]
            };
            SetTextColor(dc, COLORREF(if g.erase { 0 } else { 0x00FF_FFFF }));
            for (dx, dy) in offsets {
                let (l, t, r, b) = g.rect;
                let mut rect = RECT { left: l + dx, top: t + dy, right: r + dx, bottom: b + dy };
                let mut text = [g.ch];
                DrawTextW(dc, &mut text, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
        }
        let _ = GdiFlush();
        let bgra = std::slice::from_raw_parts(bits as *const u8, ICON * ICON * 4);
        let rgba = bgra
            .chunks_exact(4)
            .flat_map(|p| [rgb[0], rgb[1], rgb[2], p[0].max(p[1]).max(p[2])])
            .collect();
        SelectObject(dc, old_bitmap);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        Some(rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions() {
        assert!(matches!(Action::from_args(&["x", "--jump=newchat"]), Some(Action::NewChat)));
        assert!(matches!(Action::from_args(&["--jump=newcall"]), Some(Action::NewCall)));
        assert!(matches!(Action::from_args(&["--jump=chat:4F6b"]), Some(Action::Chat(h)) if h == "4f6b"));
        assert!(Action::from_args(&["--jump=chat:zz"]).is_none());
        assert!(Action::from_args(&["--jump=chat:abc"]).is_none());
        assert!(Action::from_args(&["--hidden"]).is_none());
    }

    #[test]
    fn parses_chat_report() {
        let px = "ff".repeat(ICON * ICON * 4);
        let report = format!("4f736361720a\t{px}\n416e61\t\n\t\nzz\t");
        let chats = parse_chats(&report);
        assert_eq!(chats.len(), 2);
        assert_eq!(chats[0].title, "Oscar");
        assert!(chats[0].rgba.is_some());
        assert_eq!(chats[1].title, "Ana");
        assert!(chats[1].rgba.is_none());
    }

    /// Writes the task icons to LITECHAT_ICON_PREVIEW (a folder) for a visual check.
    #[test]
    fn renders_task_icons() {
        let compose = render_glyphs(&[Glyph { ch: GLYPH_COMPOSE, size: 24, rect: (0, 0, 32, 32), erase: false }], [255; 3]).unwrap();
        assert!(compose.chunks_exact(4).any(|p| p[3] > 200), "glyph was not drawn");
        let ico = ico_from_rgba(&compose, ICON);
        assert_eq!(ico.len(), 22 + 40 + ICON * ICON * 4 + ICON * 4);
        if let Ok(dir) = std::env::var("LITECHAT_ICON_PREVIEW") {
            let call = render_glyphs(
                &[
                    Glyph { ch: GLYPH_PHONE, size: 22, rect: (0, 6, 26, 32), erase: false },
                    Glyph { ch: GLYPH_ADD, size: 13, rect: (18, 0, 32, 14), erase: true },
                    Glyph { ch: GLYPH_ADD, size: 13, rect: (18, 0, 32, 14), erase: false },
                ],
                [255; 3],
            )
            .unwrap();
            std::fs::write(Path::new(&dir).join("newchat.ico"), ico).unwrap();
            std::fs::write(Path::new(&dir).join("newcall.ico"), ico_from_rgba(&call, ICON)).unwrap();
        }
    }
}
