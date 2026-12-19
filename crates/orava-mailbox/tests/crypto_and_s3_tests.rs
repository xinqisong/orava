#![allow(clippy::unwrap_used)]
//! 密码学、AWS SigV4 签名向量、ListObjectsV2 XML 解析与公网 HTTPS 安全校验测试。

use chrono::{TimeZone, Utc};
use orava_core::{ContentHash, DeviceId, Hlc};
use orava_mailbox::{
    MailboxConfig, MailboxConfigEnvelope, MailboxConfigPayload, MailboxCredentials, MailboxCrypto,
    MailboxError, MailboxProvider, parse_list_objects_v2_xml, parse_s3_error_code, sign_v4,
    validate_public_https_url,
};
use orava_sync::GroupKey;

#[test]
fn crypto_roundtrip_aad_tamper_wrong_key_and_blob_key_hiding() {
    let key_a = GroupKey::from_bytes([0x11; 32]);
    let key_b = GroupKey::from_bytes([0x22; 32]);
    let crypto_a = MailboxCrypto::from_group_key(&key_a).unwrap();
    let crypto_a2 = MailboxCrypto::from_group_key(&key_a).unwrap();
    let crypto_b = MailboxCrypto::from_group_key(&key_b).unwrap();

    // 同一 GroupKey 派生确定性，不同 GroupKey 隔离
    assert_eq!(crypto_a.group_id(), crypto_a2.group_id());
    assert_eq!(crypto_a.group_id().len(), 64);
    assert_ne!(crypto_a.group_id(), crypto_b.group_id());

    let dev = DeviceId::from_bytes([0xAA; 32]);
    let aad = crypto_a.ops_aad(dev, 1, 64);
    let plain = b"sensitive clipboard text payload";
    let sealed1 = crypto_a.seal_ops(plain, &aad).unwrap();
    let sealed2 = crypto_a.seal_ops(plain, &aad).unwrap();
    // 随机 nonce 确保同明文密文不同
    assert_ne!(sealed1, sealed2);
    assert_eq!(crypto_a.open_ops(&sealed1, &aad).unwrap(), plain);
    assert_eq!(crypto_a2.open_ops(&sealed2, &aad).unwrap(), plain);

    // 篡改密文任意字节必须拒绝
    let mut tampered = sealed1.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    assert!(matches!(
        crypto_a.open_ops(&tampered, &aad),
        Err(MailboxError::CryptoMismatch)
    ));

    // 篡改 AAD（模拟云端把文件移动到别的路径/序号）必须拒绝
    let wrong_aad = crypto_a.ops_aad(dev, 1, 65);
    assert!(matches!(
        crypto_a.open_ops(&sealed1, &wrong_aad),
        Err(MailboxError::CryptoMismatch)
    ));

    // 不同 GroupKey 必须拒绝
    assert!(matches!(
        crypto_b.open_ops(&sealed1, &aad),
        Err(MailboxError::CryptoMismatch)
    ));

    // blob_key 使用 keyed BLAKE3，绝不泄露明文 content_hash
    let content_hash = ContentHash::compute(b"secret-screenshot.png");
    let blob_key_a = crypto_a.blob_key(content_hash);
    let blob_key_b = crypto_b.blob_key(content_hash);
    assert_eq!(blob_key_a.len(), 64);
    assert_ne!(blob_key_a, content_hash.to_hex());
    assert!(!blob_key_a.contains(&content_hash.to_hex()[..16]));
    assert_ne!(blob_key_a, blob_key_b);

    // Blob 加密解密往返 + 跨密钥拒绝
    let blob_aad = crypto_a.blob_aad(&blob_key_a);
    let blob_cipher = crypto_a.seal_blob(b"png-bytes", &blob_aad).unwrap();
    assert_eq!(
        crypto_a.open_blob(&blob_cipher, &blob_aad).unwrap(),
        b"png-bytes"
    );
    assert!(matches!(
        crypto_a.open_ops(&blob_cipher, &blob_aad),
        Err(MailboxError::CryptoMismatch)
    ));
}

#[test]
fn config_envelope_roundtrip_and_credential_redaction() {
    let key_a = GroupKey::from_bytes([0x33; 32]);
    let key_b = GroupKey::from_bytes([0x44; 32]);
    let crypto_a = MailboxCrypto::from_group_key(&key_a).unwrap();
    let crypto_b = MailboxCrypto::from_group_key(&key_b).unwrap();

    let creds = MailboxCredentials::new("AKIA_SUPER_SECRET_ID", "SUPER_SECRET_ACCESS_KEY_12345");
    let dbg = format!("{creds:?}");
    assert!(!dbg.contains("AKIA_SUPER_SECRET_ID"));
    assert!(!dbg.contains("SUPER_SECRET_ACCESS_KEY_12345"));
    assert!(dbg.contains("<redacted>"));

    let payload = MailboxConfigPayload {
        enabled: true,
        config: MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "orava-sync"),
        credentials: creds.clone(),
        config_hlc: Hlc::new(1_766_100_000_000, 3).unwrap(),
        sender: DeviceId::from_bytes([7; 32]),
    };

    let env = crypto_a.seal_config_envelope(&payload).unwrap();
    let wire = env.encode().unwrap();
    // 密文载荷中绝不能出现凭据明文
    assert!(
        !wire
            .windows(creds.secret_access_key().len())
            .any(|w| w == creds.secret_access_key().as_bytes())
    );

    let decoded_env = MailboxConfigEnvelope::decode(&wire).unwrap();
    let opened = crypto_a.open_config_envelope(&decoded_env).unwrap();
    assert_eq!(opened, payload);

    // 不同 GroupKey 拒绝
    assert!(matches!(
        crypto_b.open_config_envelope(&decoded_env),
        Err(MailboxError::CryptoMismatch)
    ));

    // 篡改信封外层 config_hlc 触发 AAD 校验失败
    let mut forged = decoded_env.clone();
    forged.config_hlc = Hlc::new(1_766_100_000_001, 0).unwrap();
    assert!(matches!(
        crypto_a.open_config_envelope(&forged),
        Err(MailboxError::CryptoMismatch)
    ));
}

#[test]
fn sigv4_matches_aws_official_s3_test_vectors() {
    // 来自 AWS S3 Signature Version 4 官方文档标准测试向量：
    // https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html
    let creds = MailboxCredentials::new(
        "AKIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    );
    let ts = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();

    // 向量 1：GET /test.txt with Range header
    let out1 = sign_v4(
        "GET",
        "/test.txt",
        &[],
        "examplebucket.s3.amazonaws.com",
        &[("Range", "bytes=0-9")],
        b"",
        &creds,
        "us-east-1",
        "s3",
        ts,
    )
    .unwrap();
    assert_eq!(
        out1.signature,
        "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );
    assert_eq!(
        out1.signed_headers,
        "host;range;x-amz-content-sha256;x-amz-date"
    );

    // 向量 2：PUT /test$file.text with body and extra headers
    let out2 = sign_v4(
        "PUT",
        "/test%24file.text",
        &[],
        "examplebucket.s3.amazonaws.com",
        &[
            ("date", "Fri, 24 May 2013 00:00:00 GMT"),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
        ],
        b"Welcome to Amazon S3.",
        &creds,
        "us-east-1",
        "s3",
        ts,
    )
    .unwrap();
    assert_eq!(
        out2.signature,
        "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
    );

    // 向量 3：GET /?lifecycle
    let out3 = sign_v4(
        "GET",
        "/",
        &[("lifecycle", "")],
        "examplebucket.s3.amazonaws.com",
        &[],
        b"",
        &creds,
        "us-east-1",
        "s3",
        ts,
    )
    .unwrap();
    assert_eq!(
        out3.signature,
        "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
    );

    // 向量 4：GET /?max-keys=2&prefix=J（刻意乱序传入验证参数排序）
    let out4 = sign_v4(
        "GET",
        "/",
        &[("prefix", "J"), ("max-keys", "2")],
        "examplebucket.s3.amazonaws.com",
        &[],
        b"",
        &creds,
        "us-east-1",
        "s3",
        ts,
    )
    .unwrap();
    assert_eq!(
        out4.signature,
        "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
    );
}

#[test]
fn list_objects_v2_xml_pagination_and_error_code_parsing() {
    let page1_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>orava-sync</Name>
  <Prefix>orava/</Prefix>
  <KeyCount>2</KeyCount>
  <MaxKeys>2</MaxKeys>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>tok/abc+123==&amp;next</NextContinuationToken>
  <Contents>
    <Key>orava/group/heads/dev1.json.enc</Key>
    <LastModified>2026-12-19T08:00:00.000Z</LastModified>
    <Size>512</Size>
  </Contents>
  <Contents>
    <Key>orava/group/ops/dev1/000000000001-000000000064.bin</Key>
    <LastModified>2026-12-19T08:01:00.000Z</LastModified>
    <Size>4096</Size>
  </Contents>
</ListBucketResult>"#;

    let page1 = parse_list_objects_v2_xml(page1_xml).unwrap();
    assert!(page1.is_truncated);
    assert_eq!(
        page1.next_continuation_token.as_deref(),
        Some("tok/abc+123==&next")
    );
    assert_eq!(page1.objects.len(), 2);
    assert_eq!(page1.objects[0].key, "orava/group/heads/dev1.json.enc");
    assert_eq!(page1.objects[0].size, 512);
    assert!(page1.objects[0].last_modified_ms.is_some());
    assert_eq!(page1.objects[1].size, 4096);

    let page2_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <IsTruncated>false</IsTruncated>
  <Contents>
    <Key>orava/group/heads/dev2.json.enc</Key>
    <Size>256</Size>
  </Contents>
</ListBucketResult>"#;
    let page2 = parse_list_objects_v2_xml(page2_xml).unwrap();
    assert!(!page2.is_truncated);
    assert!(page2.next_continuation_token.is_none());
    assert_eq!(page2.objects.len(), 1);
    assert_eq!(page2.objects[0].key, "orava/group/heads/dev2.json.enc");

    let no_bucket = br#"<Error><Code>NoSuchBucket</Code><Message>missing</Message></Error>"#;
    let no_key = br#"<Error><Code>NoSuchKey</Code><Message>missing</Message></Error>"#;
    assert_eq!(
        parse_s3_error_code(no_bucket).as_deref(),
        Some("NoSuchBucket")
    );
    assert_eq!(parse_s3_error_code(no_key).as_deref(), Some("NoSuchKey"));
}

#[test]
fn public_https_url_and_mailbox_config_validation() {
    // 合法公网 HTTPS 端点
    for valid in [
        "https://0123456789abcdef0123456789abcdef.r2.cloudflarestorage.com",
        "https://oss-cn-hangzhou.aliyuncs.com",
        "https://cos.ap-shanghai.myqcloud.com",
        "https://s3.us-east-1.amazonaws.com",
        "https://1.1.1.1:8443",
        "https://[2606:4700:4700::1111]",
    ] {
        assert!(
            validate_public_https_url(valid).is_ok(),
            "expected valid public HTTPS URL: {valid}"
        );
    }

    // 必须拒绝 HTTP、localhost、回环、链路本地、RFC1918/ULA 私网 IP、内嵌凭据等
    for invalid in [
        "http://s3.amazonaws.com",
        "ftp://s3.amazonaws.com",
        "https://localhost",
        "https://localhost:9000",
        "https://minio.localhost",
        "https://nas.local",
        "https://storage.internal",
        "https://minio",
        "https://127.0.0.1",
        "https://127.0.0.1:9000",
        "https://0.0.0.0",
        "https://10.0.0.1",
        "https://172.16.0.1",
        "https://172.31.255.254",
        "https://192.168.1.100",
        "https://169.254.169.254",
        "https://100.64.0.1",
        "https://198.18.0.1",
        "https://224.0.0.1",
        "https://[::1]",
        "https://[::]",
        "https://[fc00::1]",
        "https://[fd12:3456:789a::1]",
        "https://[fe80::1]",
        "https://[2001:db8::1]",
        "https://[::ffff:127.0.0.1]",
        "https://[::ffff:192.168.1.1]",
        "https://user:pass@s3.amazonaws.com",
        "https://s3.amazonaws.com?foo=bar",
        "https://s3.amazonaws.com#frag",
        "https://s3.amazonaws.com ",
        "",
    ] {
        assert!(
            matches!(
                validate_public_https_url(invalid),
                Err(MailboxError::InvalidConfig(_))
            ),
            "expected rejection for URL: {invalid}"
        );
    }

    // R2 预设自动拼装 endpoint
    let r2 = MailboxConfig::cloudflare_r2("a1b2c3d4e5f67890a1b2c3d4e5f67890", "my-orava-bucket");
    assert_eq!(r2.provider, MailboxProvider::R2);
    assert_eq!(
        r2.resolved_endpoint().unwrap().as_str(),
        "https://a1b2c3d4e5f67890a1b2c3d4e5f67890.r2.cloudflarestorage.com/"
    );
    assert_eq!(r2.effective_region().unwrap(), "auto");
    assert!(r2.validate().is_ok());

    // 非法前缀、非法保留天数、非法 Bucket 均拒绝
    let mut bad_prefix = r2.clone();
    bad_prefix.prefix = "../escape".to_owned();
    assert!(bad_prefix.validate().is_err());

    let mut bad_retention = r2.clone();
    bad_retention.retention_days = 14;
    assert!(bad_retention.validate().is_err());

    let mut bad_bucket = r2.clone();
    bad_bucket.bucket = "Invalid_Bucket".to_owned();
    assert!(bad_bucket.validate().is_err());
}
