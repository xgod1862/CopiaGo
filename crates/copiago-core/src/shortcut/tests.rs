use super::*;
use serde_json::{Value, json};
use std::fs;

fn valid() -> Value {
    json!({
        "version": "1.10.0",
        "minimumVersion": "1.2.3",
        "shortcutId": "0123456789abcdef0123456789abcdef",
        "changelog": "更新说明"
    })
}

#[test]
fn repository_manifest_is_usable_and_offline_target_is_pinned() {
    ShortcutConfig::parse(include_bytes!("../../../../shortcut/latest.json").to_vec()).unwrap();
    assert_eq!(
        ShortcutId::BUILTIN.share_url(),
        "https://www.icloud.com/shortcuts/774e8d2061d14a9197c4d320588b9b17"
    );
    let config = ShortcutConfig::parse(valid().to_string().into_bytes()).unwrap();
    assert_eq!(
        config.id().share_url(),
        "https://www.icloud.com/shortcuts/0123456789abcdef0123456789abcdef"
    );
}

#[test]
fn validates_both_versions_numerically_and_rejects_ambiguous_documents() {
    for key in ["version", "minimumVersion"] {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "1.2.3 ",
            "1.2.3-rc",
            "1.2.3+tag",
            "1.2.03",
            "1.+2.3",
            "１.2.3",
            "1.2.4294967296",
        ] {
            let mut doc = valid();
            doc[key] = json!(bad);
            assert!(
                ShortcutConfig::parse(doc.to_string().into_bytes()).is_none(),
                "{doc}"
            );
        }
    }
    let mut doc = valid();
    doc["minimumVersion"] = json!("1.10.1");
    assert!(ShortcutConfig::parse(doc.to_string().into_bytes()).is_none());
    for key in ["version", "minimumVersion", "shortcutId", "changelog"] {
        let mut doc = valid();
        doc.as_object_mut().unwrap().remove(key);
        assert!(ShortcutConfig::parse(doc.to_string().into_bytes()).is_none());
        doc[key] = json!(1);
        assert!(ShortcutConfig::parse(doc.to_string().into_bytes()).is_none());
    }
    for bad in [
        format!("{{\"version\":\"2.0.0\",{}", &valid().to_string()[1..]),
        format!(
            "{{\"url\":\"https://example.com\",{}",
            &valid().to_string()[1..]
        ),
        format!("{}{{}}", valid()),
        r#"["1.0.0","1.0.0","0123456789abcdef0123456789abcdef","ok"]"#.to_owned(),
    ] {
        assert!(ShortcutConfig::parse(bad.into_bytes()).is_none());
    }
}

#[test]
fn rejects_redirects_non_ids_and_bad_notes() {
    for bad in [
        "https://example.com/shortcuts/0123456789abcdef0123456789abcdef",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "00000000000000000000000000000000",
        "0123456789abcdef0123456789abcdeF",
        "0123456789abcdef0123456789abcdeg",
        "0123456789abcdef0123456789abcde/",
        "0123456789abcdef0123456789abcde?",
    ] {
        let mut doc = valid();
        doc["shortcutId"] = json!(bad);
        assert!(ShortcutConfig::parse(doc.to_string().into_bytes()).is_none());
    }
    for bad in [
        "   ",
        "null\0",
        "bad\nline",
        "bad\u{2028}line",
        &"a".repeat(2049),
    ] {
        let mut doc = valid();
        doc["changelog"] = json!(bad);
        assert!(ShortcutConfig::parse(doc.to_string().into_bytes()).is_none());
    }
}

#[test]
fn offline_cache_is_bounded_and_revalidated() {
    let dir = std::env::temp_dir().join(format!("copiago-shortcut-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join(CACHE_FILE);
    assert!(ShortcutConfig::load(&dir).is_none());
    let mut bytes = valid().to_string().into_bytes();
    bytes.resize(ShortcutConfig::MAX_BYTES, b' ');
    fs::write(&path, &bytes).unwrap();
    let cached = ShortcutConfig::load(&dir).unwrap();
    assert_ne!(cached.id(), ShortcutId::BUILTIN);
    bytes.push(b' ');
    fs::write(&path, bytes).unwrap();
    assert!(ShortcutConfig::load(&dir).is_none());
    fs::write(&path, b"{").unwrap();
    assert!(ShortcutConfig::load(&dir).is_none());
    #[cfg(windows)]
    {
        cached.save(&dir).unwrap();
        assert_eq!(ShortcutConfig::load(&dir), Some(cached));
    }
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
