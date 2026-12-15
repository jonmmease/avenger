//! The CLI owns the cache location. Each consumer has its own subdirectory.
use std::path::PathBuf;

pub(crate) fn root() -> Result<Option<PathBuf>, String> {
    resolve(|key| std::env::var_os(key).map(PathBuf::from))
}

fn resolve(var: impl Fn(&str) -> Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    if let Some(dir) = var("AVENGER_CACHE_DIR") {
        if !dir.is_absolute() {
            return Err("AVENGER_CACHE_DIR must be absolute".into());
        }
        return Ok(Some(dir));
    }

    let base = if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Caches"))
    } else if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_CACHE_HOME")
            .filter(|dir| dir.is_absolute())
            .or_else(|| var("HOME").map(|home| home.join(".cache")))
    };
    Ok(base
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("avenger")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_replaces_the_entire_cache_root() {
        let dir = std::env::current_dir().unwrap().join("custom");
        let found = resolve(|key| (key == "AVENGER_CACHE_DIR").then(|| dir.clone()));
        assert_eq!(found.unwrap(), Some(dir));
        assert!(resolve(|_| Some("relative".into())).is_err());
    }

    #[test]
    fn platform_default_is_optional() {
        let base = std::env::current_dir().unwrap();
        let found = resolve(|key| match key {
            "HOME" | "LOCALAPPDATA" => Some(base.clone()),
            "XDG_CACHE_HOME" => Some(base.join("xdg")),
            _ => None,
        });
        let expected = if cfg!(target_os = "macos") {
            "Library/Caches/avenger"
        } else if cfg!(windows) {
            "avenger"
        } else {
            "xdg/avenger"
        };
        assert_eq!(found.unwrap(), Some(base.join(expected)));
        assert_eq!(resolve(|_| None).unwrap(), None);
        assert_eq!(
            resolve(|key| (key != "AVENGER_CACHE_DIR").then(PathBuf::new)).unwrap(),
            None
        );
    }
}
