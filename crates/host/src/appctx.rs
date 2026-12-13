//! Which app is in front on the PC, so the tablet can offer tools for it.
//! Only the program name and its kind leave the PC, never window titles.

use androscreen_protocol::AppContext;

/// Known programs: (exe, friendly name, kind).
#[cfg_attr(not(windows), allow(dead_code))]
const KNOWN: &[(&str, &str, &str)] = &[
    ("powerpnt.exe", "PowerPoint", "presentation"),
    ("soffice.bin", "LibreOffice", "document"),
    ("chrome.exe", "Chrome", "browser"),
    ("msedge.exe", "Edge", "browser"),
    ("firefox.exe", "Firefox", "browser"),
    ("brave.exe", "Brave", "browser"),
    ("opera.exe", "Opera", "browser"),
    ("vivaldi.exe", "Vivaldi", "browser"),
    ("winword.exe", "Word", "document"),
    ("onenote.exe", "OneNote", "document"),
    ("notepad.exe", "Notepad", "document"),
    ("excel.exe", "Excel", "spreadsheet"),
    ("mspaint.exe", "Paint", "drawing"),
    ("photoshop.exe", "Photoshop", "drawing"),
    ("illustrator.exe", "Illustrator", "drawing"),
    ("krita.exe", "Krita", "drawing"),
    ("clipstudiopaint.exe", "Clip Studio Paint", "drawing"),
    ("inkscape.exe", "Inkscape", "drawing"),
    ("gimp-2.10.exe", "GIMP", "drawing"),
    ("gimp-3.0.exe", "GIMP", "drawing"),
    ("whiteboard.exe", "Whiteboard", "drawing"),
    ("acrobat.exe", "Acrobat", "pdf"),
    ("acrord32.exe", "Acrobat Reader", "pdf"),
    ("sumatrapdf.exe", "SumatraPDF", "pdf"),
    ("vlc.exe", "VLC", "media"),
    ("wmplayer.exe", "Media Player", "media"),
    ("video.ui.exe", "Media Player", "media"),
    ("microsoft.media.player.exe", "Media Player", "media"),
    ("spotify.exe", "Spotify", "media"),
    ("code.exe", "VS Code", "code"),
    ("cursor.exe", "Cursor", "code"),
    ("devenv.exe", "Visual Studio", "code"),
    ("idea64.exe", "IntelliJ IDEA", "code"),
    ("pycharm64.exe", "PyCharm", "code"),
    ("studio64.exe", "Android Studio", "code"),
    ("explorer.exe", "File Explorer", "files"),
];

/// Builds the context for a program. `class` is the foreground window's
/// class name, used to spot a PowerPoint slide show.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn classify(exe_path: &str, class: &str) -> AppContext {
    let exe = exe_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    let (name, kind) = KNOWN
        .iter()
        .find(|(e, _, _)| *e == exe)
        .map(|(_, n, k)| (n.to_string(), k.to_string()))
        .unwrap_or_else(|| {
            let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
            let mut c = stem.chars();
            let pretty = c
                .next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default();
            (pretty, "other".to_string())
        });
    // PowerPoint's slide show window is "screenClass".
    let slideshow = kind == "presentation" && class.eq_ignore_ascii_case("screenClass");
    AppContext {
        exe,
        name,
        kind,
        slideshow,
    }
}

/// The app in front right now, if it can be found.
#[cfg(windows)]
pub fn current() -> Option<AppContext> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(classify(&path, &class))
    }
}

#[cfg(not(windows))]
pub fn current() -> Option<AppContext> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_apps() {
        let c = classify(
            r"C:\Program Files\Microsoft Office\root\Office16\POWERPNT.EXE",
            "screenClass",
        );
        assert_eq!(
            (c.name.as_str(), c.kind.as_str(), c.slideshow),
            ("PowerPoint", "presentation", true)
        );
        let c = classify(r"C:\x\POWERPNT.EXE", "PPTFrameClass");
        assert!(!c.slideshow);
        let c = classify(r"C:\x\chrome.exe", "Chrome_WidgetWin_1");
        assert_eq!(c.kind, "browser");
        let c = classify(r"C:\Tools\myapp.exe", "");
        assert_eq!((c.name.as_str(), c.kind.as_str()), ("Myapp", "other"));
    }
}
