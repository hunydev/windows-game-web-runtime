pub(crate) fn api_arg_count(_dll: &str, name: &str) -> Option<usize> {
    let count = match name {
        "GetVersion" | "GetTickCount" | "GetProcessHeap" | "GetCommandLineA" | "joyGetNumDevs" => 0,
        "GetModuleHandleA"
        | "GetStartupInfoA"
        | "GetVersionExA"
        | "GetLastError"
        | "GetEnvironmentStrings"
        | "GetEnvironmentStringsW"
        | "FreeEnvironmentStringsA"
        | "FreeEnvironmentStringsW"
        | "GetACP"
        | "GetOEMCP"
        | "SetHandleCount"
        | "GetStdHandle"
        | "GlobalLock"
        | "GlobalUnlock"
        | "GlobalFree"
        | "LocalFree"
        | "GlobalHandle"
        | "PostQuitMessage"
        | "GetAsyncKeyState"
        | "GetKeyboardState"
        | "UnhookWindowsHookEx"
        | "GetSystemMetrics"
        | "UpdateWindow"
        | "SetCursor"
        | "GetDC"
        | "GetStockObject"
        | "DeleteObject"
        | "DeleteDC"
        | "CloseHandle"
        | "GetFileType"
        | "lstrlenA"
        | "RegCloseKey"
        | "midiOutReset"
        | "midiStreamPause"
        | "midiStreamRestart"
        | "midiStreamClose"
        | "TranslateMessage"
        | "DispatchMessageA"
        | "timeBeginPeriod"
        | "timeEndPeriod"
        | "timeKillEvent"
        | "GetLocalTime"
        | "GetSystemTime"
        | "GetCursorPos"
        | "CreateFontIndirectA" => 1,
        "FindWindowA"
        | "FindFirstFileA"
        | "GetProcAddress"
        | "LoadLibraryA"
        | "LoadIconA"
        | "LoadCursorA"
        | "ShowWindow"
        | "ReleaseDC"
        | "SetStdHandle"
        | "FlushFileBuffers"
        | "GlobalAlloc"
        | "LocalAlloc"
        | "GetFileSize"
        | "GetClientRect"
        | "ScreenToClient"
        | "timeGetDevCaps"
        | "midiOutShortMsg"
        | "midiOutSetVolume"
        | "midiOutGetVolume"
        | "joyGetPosEx"
        | "lstrcpyA"
        | "lstrcatA"
        | "lstrcmpA"
        | "RegDeleteKeyA"
        | "RegDeleteValueA"
        | "SelectObject"
        | "GetTextMetricsA"
        | "SetBkMode"
        | "SetTextColor"
        | "FileTimeToSystemTime"
        | "FileTimeToLocalFileTime"
        | "KillTimer"
        | "wsprintfA" => 2,
        "GetModuleFileNameA"
        | "HeapCreate"
        | "HeapFree"
        | "HeapAlloc"
        | "InvalidateRect"
        | "midiOutUnprepareHeader"
        | "midiOutPrepareHeader"
        | "midiStreamProperty"
        | "midiStreamOut"
        | "DirectDrawCreate"
        | "DirectSoundCreate"
        | "joyGetDevCapsA" => 3,
        "GetFileTime"
        | "DirectInputCreateA"
        | "MCIWndCreateA"
        | "mciSendStringA"
        | "MessageBoxA"
        | "DefWindowProcA"
        | "PostMessageA"
        | "SendMessageA"
        | "AdjustWindowRectEx"
        | "SetWindowsHookExA"
        | "CallNextHookEx"
        | "SetFilePointer"
        | "GetSystemPaletteEntries"
        | "GetMessageA"
        | "SetTimer" => 4,
        "ReadFile" | "WriteFile" | "PeekMessageA" | "timeSetEvent" | "RegOpenKeyExA"
        | "TextOutA" => 5,
        "MultiByteToWideChar"
        | "WideCharToMultiByte"
        | "LCMapStringA"
        | "LCMapStringW"
        | "GetStringTypeA"
        | "GetStringTypeW"
        | "RegQueryValueExA"
        | "RegSetValueExA" => 6,
        "RegEnumKeyExA" | "RegEnumValueA" => 8,
        "RegCreateKeyExA" => 9,
        "midiStreamOpen" => 6,
        "CreateFileA" => 7,
        "RegisterClassA" => 1,
        "CreateWindowExA" => 12,
        _ => return None,
    };
    Some(count)
}

pub(crate) fn is_cdecl_api(name: &str) -> bool {
    matches!(name, "wsprintfA")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_arg_count_covers_import_dispatch_examples() {
        assert_eq!(api_arg_count("KERNEL32.dll", "GetTickCount"), Some(0));
        assert_eq!(api_arg_count("USER32.dll", "PeekMessageA"), Some(5));
        assert_eq!(api_arg_count("GDI32.dll", "TextOutA"), Some(5));
        assert_eq!(api_arg_count("DDRAW.dll", "DirectDrawCreate"), Some(3));
        assert_eq!(api_arg_count("DSOUND.dll", "DirectSoundCreate"), Some(3));
        assert_eq!(api_arg_count("WINMM.dll", "midiStreamOpen"), Some(6));
    }

    #[test]
    fn cdecl_table_is_limited_to_wsprintf_a() {
        assert!(is_cdecl_api("wsprintfA"));
        assert!(!is_cdecl_api("PeekMessageA"));
        assert!(!is_cdecl_api("TextOutA"));
    }
}
