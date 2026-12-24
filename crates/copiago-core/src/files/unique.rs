//! Collision policy for an already sanitized Windows leaf name. Production
//! callers attempt an atomic no-replace rename, not a check-then-write.
use std::io::{self, ErrorKind};

pub(crate) fn take_bounded_utf16(
    chars: impl Iterator<Item = char>,
    max_chars: usize,
    max_utf16: usize,
) -> String {
    let mut out = String::new();
    let mut utf16_count = 0;
    for character in chars.take(max_chars) {
        let units = character.len_utf16();
        if utf16_count + units > max_utf16 {
            break;
        }
        out.push(character);
        utf16_count += units;
    }
    out
}

pub(crate) fn publish<T>(
    name: &str,
    mut rename: impl FnMut(&str) -> io::Result<T>,
) -> io::Result<T> {
    let (stem, ext) = name.rsplit_once('.').ok_or(ErrorKind::InvalidInput)?;
    let mut candidate = name.to_owned();
    for index in 1..=10000 {
        match rename(&candidate) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            result => return result,
        }
        let suffix = format!(" ({index}).{ext}");
        let units = 255usize
            .checked_sub(suffix.encode_utf16().count())
            .ok_or(ErrorKind::InvalidInput)?;
        candidate = take_bounded_utf16(stem.chars(), units, units) + &suffix;
    }
    Err(ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn repeated_names_preserve_every_payload_and_the_final_extension() {
        let mut files = HashMap::new();
        for bytes in ["first", "second", "third"] {
            publish("整理 1.tar.gz", |name| {
                if files.contains_key(name) {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                files.insert(name.to_owned(), bytes);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(files["整理 1.tar.gz"], "first");
        assert_eq!(files["整理 1.tar (1).gz"], "second");
        assert_eq!(files["整理 1.tar (2).gz"], "third");
    }

    #[test]
    fn retry_is_utf16_bounded_without_splitting_an_emoji() {
        let name = format!("{}.{}", "📄".repeat(120), "x".repeat(14));
        let mut calls = 0;
        let leaf = publish(&name, |candidate| {
            calls += 1;
            if calls <= 10 {
                return Err(ErrorKind::AlreadyExists.into());
            }
            Ok(candidate.to_owned())
        })
        .unwrap();
        assert!(leaf.encode_utf16().count() <= 255);
        assert_eq!(
            leaf,
            format!("{} (10).{}", "📄".repeat(117), "x".repeat(14))
        );
    }

    #[test]
    fn storage_failure_is_not_a_collision() {
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::StorageFull,
            ErrorKind::NotFound,
        ] {
            let mut calls = 0;
            let result: io::Result<()> = publish("original.pdf", |_| {
                calls += 1;
                Err(kind.into())
            });
            assert_eq!(calls, 1);
            assert_eq!(result.unwrap_err().kind(), kind);
        }
    }
}
