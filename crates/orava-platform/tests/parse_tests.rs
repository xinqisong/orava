use orava_platform::parse::{
    extract_process_name, files_to_uri_list, is_sensitive_format_name, is_windows_history_excluded,
    uri_list_to_files,
};

#[test]
fn detects_cross_platform_sensitive_format_names() {
    for sensitive in [
        "ExcludeClipboardContentFromMonitorProcessing",
        "excludeclipboardcontentfrommonitorprocessing",
        "Clipboard Viewer Ignore",
        "org.nspasteboard.ConcealedType",
        "org.nspasteboard.TransientType",
        "x-kde-passwordManagerHint",
    ] {
        assert!(is_sensitive_format_name(sensitive), "missed {sensitive}");
    }

    assert!(!is_sensitive_format_name("CF_UNICODETEXT"));
    assert!(!is_sensitive_format_name("HTML Format"));
}

#[test]
fn parses_windows_history_excluded_dword() {
    assert!(is_windows_history_excluded(&0u32.to_le_bytes()));
    assert!(!is_windows_history_excluded(&1u32.to_le_bytes()));
    assert!(!is_windows_history_excluded(&[0, 0]));
}

#[test]
fn extracts_clean_process_name_from_paths() {
    assert_eq!(
        extract_process_name(r"C:\Program Files\Google\Chrome\Application\chrome.exe").as_deref(),
        Some("chrome.exe")
    );
    assert_eq!(
        extract_process_name("/Applications/Code.app/Contents/MacOS/Electron").as_deref(),
        Some("Electron")
    );
    assert_eq!(extract_process_name("   "), None);
}

#[test]
fn roundtrips_uri_list_ignoring_comments() {
    let files = vec!["C:\\a.txt".to_owned(), "C:\\b.png".to_owned()];
    let encoded = files_to_uri_list(&files);
    assert_eq!(uri_list_to_files(&encoded), files);
    assert_eq!(
        uri_list_to_files("# comment\r\nC:\\a.txt\r\n\r\nC:\\b.png\r\n"),
        files
    );
}
