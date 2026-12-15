//! Package specifiers shared by editors and native projects.
#[cfg(all(feature = "store", not(target_arch = "wasm32")))]
mod store;
#[cfg(all(feature = "store", not(target_arch = "wasm32")))]
pub use store::*;

/// Return the bare name and range of a public JS package. An empty range
/// means the latest stable version. SQL accepts a subset of npm ranges.
pub fn specifier(text: &str) -> Result<(&str, &str), String> {
    fn component(s: &str) -> bool {
        s.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    }
    let invalid = || format!("Invalid npm package or version {text:?}");
    if text.len() > 256 || text.is_empty() {
        return Err(invalid());
    }
    let (name, range) = match text.rsplit_once('@') {
        Some(("", _)) | None => (text, ""),
        Some((n, "*")) => (n, ""),
        Some((_, "")) => return Err(invalid()),
        Some((n, v)) => (n, v),
    };
    let valid = if let Some(scoped) = name.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(a, b)| component(a) && component(b))
    } else {
        component(name)
    };
    if !valid || name.len() > 214 || matches!(name, "node_modules" | "favicon.ico") {
        return Err(invalid());
    }
    if !range.is_empty() {
        let digits = range.strip_prefix(['^', '~']).unwrap_or(range);
        let mut count = 0;
        for part in digits.split('.') {
            if part.is_empty()
                || (part.starts_with('0') && part.len() > 1)
                || !part.bytes().all(|b| b.is_ascii_digit())
                || !matches!(part.parse::<u64>(), Ok(0..=9_007_199_254_740_991))
            {
                return Err(invalid());
            }
            count += 1;
        }
        if count > 3 || (range != digits && count != 3) {
            return Err(invalid());
        }
    }
    Ok((name, range))
}

#[test]
fn scoped_names_and_ranges() {
    assert_eq!(
        specifier("@turf/distance@^7.2.0").unwrap(),
        ("@turf/distance", "^7.2.0")
    );
    assert_eq!(specifier("@scope/pkg@*"), specifier("@scope/pkg"));
    for bad in [
        "a/b",
        "@a",
        "../a",
        "a@",
        "a@-1",
        "a@01",
        "a@~1",
        "a@next",
        "a@1.0.0-rc",
        "A",
        "https://x",
        "a@npm:y",
    ] {
        assert!(specifier(bad).is_err(), "{bad}");
    }
}
