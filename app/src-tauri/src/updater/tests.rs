use super::download::{BoundedHasher, checksum, verify_disk};
use super::*;

const SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const NAME: &str = "Orava_1.10.0_x64-setup.exe";

fn release() -> Release {
    serde_json::from_value(serde_json::json!({
        "tag_name":"v1.10.0","draft":false,"prerelease":false,
        "html_url":format!("{RELEASES}tag/v1.10.0"),
        "assets":([NAME,SUMS].map(|name|serde_json::json!({
            "name":name,"size":3,"browser_download_url":format!("{RELEASES}download/v1.10.0/{name}")
        })))
    }))
    .unwrap()
}

#[test]
fn only_newer_stable_versions() {
    assert_eq!(version("v1.2.3"), version("1.2.3"));
    for tag in [
        "",
        "01.2.3",
        "1.02.3",
        "1.0",
        "v1.0.0-alpha",
        "1.0.1+dev",
        "1.0.0.1",
        "+1.2.3",
        "1.2.3 ",
        "v1.2.-1",
        "1..0",
        "1.1.18446744073709551616",
    ] {
        assert!(version(tag).is_err(), "{tag}");
    }
    for current in ["1.10.0", "1.10.1", "2.0.0"] {
        assert_eq!(
            release().check(current, true).unwrap().dto.status,
            UpdateStatus::UpToDate
        );
    }
    for draft in [true, false] {
        let r = Release {
            draft,
            prerelease: !draft,
            ..release()
        };
        assert_eq!(
            r.check("1.0.0", true).unwrap().dto.status,
            UpdateStatus::UpToDate
        );
    }
    let checked = release().check("1.9.99", true).unwrap();
    assert_eq!(checked.dto.status, UpdateStatus::Available);
    assert_eq!(checked.dto.asset_name.as_deref(), Some(NAME));
    assert!(checked.dto.can_auto_install);
    assert!(
        !release()
            .check("1.9.99", false)
            .unwrap()
            .dto
            .can_auto_install
    );
}

#[test]
fn exact_assets_bound_to_same_release() {
    let mut r = release();
    r.assets.pop();
    assert!(matches!(r.check("0.0.1", true), Err(AssetMissing)));
    let mut r = release();
    r.assets[0].size = u64::from(LIMIT) + 1;
    assert!(matches!(r.check("0.0.1", true), Err(InvalidMetadata)));
    let mut r = release();
    r.assets[1].browser_download_url = format!("{RELEASES}download/v1.9.0/{SUMS}");
    assert!(matches!(r.check("0.0.1", true), Err(InvalidMetadata)));
}

#[test]
fn strict_pages_downloads_and_every_redirect() {
    for host in [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "github-releases.githubusercontent.com",
    ] {
        let url = Url::parse(&format!("https://{host}/path?token=value")).unwrap();
        assert!(http::allowed(&url));
        assert!(http::redirect_ok(&url, 5));
        assert!(!http::redirect_ok(&url, 6));
    }
    for target in [
        "http://github.com",
        "https://github.com.example.com",
        "https://api.github.com",
        "https://github.com@evil.org",
        "https://user@github.com",
        "https://github.com:8080",
        "https://127.0.0.1",
    ] {
        let url = Url::parse(target).unwrap();
        assert!(!http::allowed(&url));
        assert!(!http::redirect_ok(&url, 1));
    }
    for suffix in [
        "tag/v1.0.0?redirect=bad",
        "tag/../issues",
        "tag/v1.0.0#x",
        "tag/%2E%2E",
        "download/v1.2.3/a.exe",
    ] {
        assert!(release_tag(&format!("{RELEASES}{suffix}")).is_err());
    }
    assert!(release_tag("https://github.com/other/orava/releases/tag/v1.0.0").is_err());
}

#[test]
fn checksum_requires_unique_exact_filename_and_hex() {
    for sep in ["  ", " *"] {
        let data = format!("{SHA}  other\r\n{}{sep}{NAME}\r\n", SHA.to_uppercase());
        assert_eq!(checksum(data.as_bytes(), NAME).unwrap(), SHA);
    }
    for line in [
        format!("{SHA} {NAME}"),
        format!("{}  {NAME}", "g".repeat(64)),
        format!("{}  {NAME}", "0".repeat(63)),
        format!("{SHA}  {NAME}.bak"),
        format!("{SHA}  ./{NAME}"),
        format!("{SHA}  ../{NAME}"),
        format!("{SHA}  subdir/{NAME}"),
        format!("{SHA}  {NAME}\n{SHA} *{NAME}"),
    ] {
        assert!(checksum(line.as_bytes(), NAME).is_err(), "{line}");
    }
}

#[test]
fn streamed_and_disk_hash_both_required() {
    for (tail, result) in [(b"bc", Ok(())), (b"bd", Err(ChecksumMismatch))] {
        let mut s = BoundedHasher::default();
        s.push(b"a", 3).unwrap();
        s.push(tail, 3).unwrap();
        assert_eq!(s.verify(3, SHA), result);
    }
    let mut s = BoundedHasher::default();
    for _ in 0..128 {
        s.push(&vec![0; 1024 * 1024], LIMIT).unwrap();
    }
    assert_eq!(s.push(&[0], LIMIT), Err(InvalidMetadata));
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"abc").unwrap();
    verify_disk(file.path(), 3, SHA).unwrap();
    std::fs::write(file.path(), b"abd").unwrap();
    assert_eq!(verify_disk(file.path(), 3, SHA), Err(ChecksumMismatch));
}

#[tokio::test]
async fn install_rejects_mismatched_version_and_unsupported_build() {
    let dir = tempfile::tempdir().unwrap();
    let checked = release().check("1.9.99", true).unwrap();
    assert_eq!(
        install(&checked, "1.11.0", dir.path().to_path_buf(), |_| {}).await,
        Err(InvalidMetadata)
    );
    assert_eq!(
        install(&checked, CURRENT, dir.path().to_path_buf(), |_| {}).await,
        Err(InvalidMetadata)
    );
    let manual = release().check("1.9.99", false).unwrap();
    assert!(!manual.dto.can_auto_install);
    assert_eq!(
        install(&manual, "1.10.0", dir.path().to_path_buf(), |_| {}).await,
        Err(InstallFailed)
    );
    // 测试编译属于 debug_assertions，运行时必须拒绝自动安装以保护正式版。
    assert!(!can_auto_install_runtime());
}

#[test]
fn stable_http_and_timeout_codes() {
    for (status, code) in [
        (404, "update_not_found_or_private"),
        (403, "update_rate_limited"),
        (429, "update_rate_limited"),
        (500, "update_network_error"),
        (302, "update_invalid_metadata"),
    ] {
        assert_eq!(
            serde_json::to_value(http::status(status).unwrap_err()).unwrap(),
            code
        );
    }
    assert_eq!(
        serde_json::to_value(http::transport_error(true)).unwrap(),
        "update_timeout"
    );
}

#[test]
fn legacy_settings_do_not_opt_in() {
    use crate::state::AppSettings;
    assert!(!AppSettings::default().auto_check_updates);
    let mut old = serde_json::to_value(AppSettings::default()).unwrap();
    old.as_object_mut().unwrap().remove("autoCheckUpdates");
    old["maxItems"] = 555.into();
    let settings = AppSettings::from_disk(&old.to_string()).unwrap();
    assert!(!settings.auto_check_updates);
    assert_eq!(settings.max_items, 555);
    old["autoCheckUpdates"] = true.into();
    assert!(
        AppSettings::from_disk(&old.to_string())
            .unwrap()
            .auto_check_updates
    );
}
