//! The paths of the imports of a project's stylesheets.

/// The path, relative to the project's root, of the import `url` of the stylesheet at `importer`,
/// itself a path relative to the root: the names of `url` after the directory of `importer`, where
/// `..` leaves a directory. An import is a path relative to the stylesheet that holds it, so a URL
/// that starts with `/`, that names a scheme such as `std:`, or that holds `\` is an error, and so
/// is a path that goes above the root.
pub fn resolve_import(url: &str, importer: &str) -> Result<String, String> {
    let scheme = url.split_once(':').map(|(scheme, _)| scheme);
    let not_relative =
        || "an import is a path relative to the stylesheet that holds it".to_string();
    if url.starts_with('/')
        || url.contains('\\')
        || importer.contains('\\')
        || scheme.is_some_and(|scheme| !scheme.contains('/'))
    {
        return Err(not_relative());
    }
    let mut names: Vec<&str> = (importer.split('/'))
        .filter(|name| !matches!(*name, "" | "."))
        .collect();
    names.pop();
    for name in url.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                names.pop().ok_or("the path goes above the project root")?;
            }
            name => names.push(name),
        }
    }
    match names.is_empty() {
        true => Err(not_relative()),
        false => Ok(names.join("/")),
    }
}

/// Resolve a SQL stylesheet path (`IMPORT STYLESHEET` or `OPTIONS (stylesheet = ...)`).
///
/// Paths starting with `./` or `../` resolve relative to `declaring_file` (staying inside the
/// project root). Bare paths resolve under `style_root`. When `allow_std` is true, standard
/// stylesheets (`std:base.css`, `std:reset.css`, `std:vegalite.css`) pass through unchanged.
pub fn resolve_sql_stylesheet(
    url: &str,
    declaring_file: &str,
    style_root: &str,
    allow_std: bool,
) -> Result<String, String> {
    if url.starts_with("std:") {
        if !allow_std {
            return Err("standard stylesheets cannot be used here".into());
        }
        return match url {
            "std:base.css" | "std:reset.css" | "std:vegalite.css" => Ok(url.to_owned()),
            _ => Err("unknown standard stylesheet".into()),
        };
    }
    if url.starts_with("./") || url.starts_with("../") {
        return resolve_import(url, declaring_file);
    }
    let relative = resolve_import(url, "entry.css")?;
    let root = style_root.trim_end_matches('/');
    if root.is_empty() || root == "." {
        Ok(relative)
    } else {
        Ok(format!("{root}/{relative}"))
    }
}

/// Resolve a script import under the styles root. The project loader and editor
/// use the same path for lookup, including `./` and nested directories.
pub fn stylesheet_path(url: &str) -> Result<String, String> {
    if url.starts_with("std:") {
        return match url {
            "std:base.css" | "std:reset.css" | "std:vegalite.css" => Ok(url.to_owned()),
            _ => Err("unknown standard stylesheet".into()),
        };
    }
    resolve_import(url, "entry.css")
}

#[cfg(test)]
mod tests {
    use super::{resolve_import, resolve_sql_stylesheet};

    #[test]
    fn an_import_resolves_after_the_directory_of_its_stylesheet() {
        assert_eq!(
            resolve_import("theme.css", "styles/chart.css").unwrap(),
            "styles/theme.css"
        );
        assert_eq!(
            resolve_import("../base.css", "styles/chart.css").unwrap(),
            "base.css"
        );
        assert_eq!(
            resolve_import("./a/./b.css", "chart.css").unwrap(),
            "a/b.css"
        );
        for url in [
            "/abs.css",
            "std:base.css",
            "https://x/y.css",
            "a\\b.css",
            "../../up.css",
        ] {
            assert!(resolve_import(url, "styles/chart.css").is_err(), "{url}");
        }
    }

    #[test]
    fn sql_stylesheet_paths_use_style_root_for_bare_and_file_dir_for_relative() {
        assert_eq!(
            resolve_sql_stylesheet("print.css", "charts/a.av.sql", "styles", true).unwrap(),
            "styles/print.css"
        );
        assert_eq!(
            resolve_sql_stylesheet("team/common.css", "modules/team/ui.av.sql", "styles", false)
                .unwrap(),
            "styles/team/common.css"
        );
        assert_eq!(
            resolve_sql_stylesheet("./common.css", "modules/team/ui.av.sql", "styles", false)
                .unwrap(),
            "modules/team/common.css"
        );
        assert_eq!(
            resolve_sql_stylesheet("../shared/c.css", "modules/team/ui.av.sql", "styles", false)
                .unwrap(),
            "modules/shared/c.css"
        );
        assert_eq!(
            resolve_sql_stylesheet("./local.css", "charts/a.av.sql", "styles", true).unwrap(),
            "charts/local.css"
        );
        assert_eq!(
            resolve_sql_stylesheet("std:reset.css", "charts/a.av.sql", "styles", true).unwrap(),
            "std:reset.css"
        );
        assert!(
            resolve_sql_stylesheet("std:reset.css", "modules/a.av.sql", "styles", false).is_err()
        );
        assert!(resolve_sql_stylesheet("/abs.css", "charts/a.av.sql", "styles", true).is_err());
        assert!(
            resolve_sql_stylesheet("../../outside.css", "charts/a.av.sql", "styles", true).is_err()
        );
    }
}
