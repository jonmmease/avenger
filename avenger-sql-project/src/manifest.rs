//! The manifest `avenger.toml`, which marks a project's root and gives the paths of its roles.

use std::{fmt, ops::Range};

use serde::Deserialize;
use toml::Spanned;

/// The name of the manifest, at the root of a project.
pub const MANIFEST: &str = "avenger.toml";

/// Scripts and modules share this suffix. Their directory determines their role.
pub const SCRIPT_SUFFIX: &str = ".av.sql";

/// The suffix of the name of a Quarto document, whose `{avenger-sql}` cells are chart scripts
/// of its project.
pub const DOCUMENT_SUFFIX: &str = ".av.qmd";

/// The version of the project format that this crate reads.
pub const FORMAT: i64 = 1;

/// The manifest of a project, `avenger.toml`. All fields are optional, with the defaults of [`Manifest::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub wasm: WasmSection,
    pub npm: NpmSection,
    pub project: ProjectSection,
    pub data: DataSection,
    pub images: ImagesSection,
    pub style: StyleSection,
    pub modules: ModulesSection,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct WasmSection {
    pub build: std::collections::BTreeMap<String, WasmBuild>,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WasmBuild {
    pub manifest: String,
    pub output: String,
}

/// Local storage policy for managed JavaScript libraries.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct NpmSection {
    pub vendor: bool,
}

pub(crate) const VENDOR: &str = "vendor/avenger/jsdelivr";
pub(crate) fn managed(path: &str) -> bool {
    path == VENDOR || crate::path::strip_root(VENDOR, path).is_some()
}

/// `[project]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSection {
    pub name: String,
    /// The version of the project format, which a later avenger reads to migrate an older
    /// project. This crate reads [`FORMAT`] only.
    pub format: i64,
}

/// `[data]` sets the root for relative table file paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataSection {
    /// The data root, the directory that the URIs of the project's files are relative to:
    /// `data` by default, and the empty path for the project's root.
    pub root: String,
}

impl DataSection {
    /// The path under the data root of the file at `path`, relative to the project's root, or
    /// `None` for a file outside the data root.
    pub fn under_root<'a>(&self, path: &'a str) -> Option<&'a str> {
        crate::path::strip_root(&self.root, path)
    }

    /// The path from the project's root of the file at `path`, relative to the data root.
    pub fn from_root(&self, path: &str) -> String {
        crate::path::join_root(&self.root, path)
    }
}

/// `[images]` selects the directory of local image marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagesSection {
    /// Project-relative directory, `images` by default. Interactive pages
    /// publish all eligible images in this directory.
    pub root: String,
}

/// `[style]`: the styles root and the entry stylesheet.
#[derive(Clone, Debug)]
pub struct StyleSection {
    /// The styles root, the directory under which the manifest names the entry stylesheet:
    /// `styles` by default, and the empty path for the project's root.
    pub root: String,
    /// The entry stylesheet, a path under the styles root, `main.css` by default, whose
    /// `@import` rules load the project's other stylesheets in cascade order.
    pub stylesheet: String,
    /// The range of the stylesheet's string in the manifest, or `None` for the default.
    pub range: Option<Range<usize>>,
    /// The line of the start of `range`, from 1.
    pub line: Option<usize>,
}

impl StyleSection {
    /// The path of the entry stylesheet from the project's root: the styles root and the
    /// stylesheet under it, `styles/main.css` by default.
    pub fn entry(&self) -> String {
        crate::path::join_root(&self.root, &self.stylesheet)
    }
}

impl PartialEq for StyleSection {
    /// Sections are equal when their roots and their stylesheets are, wherever the manifest
    /// writes them.
    fn eq(&self, other: &StyleSection) -> bool {
        self.root == other.root && self.stylesheet == other.stylesheet
    }
}

impl Eq for StyleSection {}

/// `[modules]`: the modules that `IMPORT MODULE` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModulesSection {
    /// The directory whose `.av.sql` files are the modules, where `IMPORT MODULE a.b` finds
    /// `a/b.av.sql`: `modules` by default. It is a directory under the project's root, not the
    /// root, whose scripts would all be modules.
    pub root: String,
}

/// An error of a manifest, at a range of its text when it has one.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct ManifestError {
    pub message: String,
    /// The range of the error's key or value in the manifest's text.
    pub range: Option<Range<usize>>,
    /// The line of the start of `range`, from 1.
    pub line: Option<usize>,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{MANIFEST}:{line}: {}", self.message),
            None => write!(f, "{MANIFEST}: {}", self.message),
        }
    }
}

/// The role of a file of a project. A hidden file, one with a name on its path that starts
/// with `.`, has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// A `.av.sql` file outside the modules root.
    ChartScript,
    /// A `.av.sql` file under the modules root, with its module path: `a/b.av.sql` is `a.b`.
    Module(Vec<String>),
    /// A project stylesheet.
    Stylesheet,
    /// A Quarto document with the `.av.qmd` suffix.
    Document,
}

impl Manifest {
    /// The manifest of a project named `name` with the default of every field.
    pub fn new(name: impl Into<String>) -> Manifest {
        Manifest {
            wasm: Default::default(),
            npm: NpmSection::default(),
            project: ProjectSection {
                name: name.into(),
                format: FORMAT,
            },
            data: DataSection {
                root: "data".into(),
            },
            images: ImagesSection {
                root: "images".into(),
            },
            style: StyleSection {
                root: "styles".into(),
                stylesheet: "main.css".into(),
                range: None,
                line: None,
            },
            modules: ModulesSection {
                root: "modules".into(),
            },
        }
    }

    /// The text of the smallest manifest of a project named `name`: the `[project]` section with
    /// the name alone, which [`Manifest::parse`] reads as [`Manifest::new`] of the name. An
    /// editor writes it for a new project.
    pub fn smallest(name: &str) -> String {
        let mut quoted = String::from('"');
        for c in name.chars() {
            match c {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", c as u32)),
                c => quoted.push(c),
            }
        }
        quoted.push('"');
        format!("[project]\nname = {quoted}\n")
    }

    /// Parses the text of a manifest. An unknown section or key, a value of the wrong type, an
    /// empty `name`, a `format` other than [`FORMAT`], an invalid pattern, a path or a pattern
    /// that is not relative to the root, and using the project root for modules or images are errors. A path
    /// or a pattern is relative to the root when it does not start with `/` and has no `..` name
    /// and no `\`, and it reads without its `.` names and its empty names, so
    /// `./charts//*.av.sql` is `charts/*.av.sql`, and `.` is the root.
    pub fn parse(text: &str) -> Result<Manifest, ManifestError> {
        Self::parse_with_name(text, "project")
    }

    pub(crate) fn parse_with_name(
        text: &str,
        default_name: &str,
    ) -> Result<Manifest, ManifestError> {
        let line = |error: ManifestError| ManifestError {
            line: (error.range.as_ref()).map(|range| line_of(text, range.start)),
            ..error
        };
        let raw: RawManifest = toml::from_str(text).map_err(|error| {
            line(ManifestError {
                message: error.message().to_string(),
                range: error.span(),
                line: None,
            })
        })?;
        raw.validate(text, default_name).map_err(line)
    }

    /// The role of the file at `path`, relative to the root, or `None` for a file without one,
    /// such as a data file or a hidden file.
    pub fn role(&self, path: &str) -> Option<Role> {
        if path.split('/').any(|name| name.starts_with('.')) {
            return None;
        }
        if let Some(file) = path.strip_suffix(SCRIPT_SUFFIX) {
            return Some(match crate::path::strip_root(&self.modules.root, file) {
                Some(module) => Role::Module(module.split('/').map(str::to_owned).collect()),
                None => Role::ChartScript,
            });
        }
        if path.ends_with(".css") {
            return Some(Role::Stylesheet);
        }
        path.ends_with(DOCUMENT_SUFFIX).then_some(Role::Document)
    }
}

/// The line of the byte `offset` of `text`, from 1.
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[serde(default)]
    npm: NpmSection,
    #[serde(default)]
    wasm: WasmSection,
    #[serde(default)]
    project: RawProject,
    #[serde(default)]
    data: RawRoot,
    #[serde(default)]
    images: RawRoot,
    #[serde(default)]
    style: RawStyle,
    #[serde(default)]
    modules: RawRoot,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProject {
    name: Option<Spanned<String>>,
    format: Option<Spanned<i64>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoot {
    root: Option<Spanned<String>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStyle {
    root: Option<Spanned<String>>,
    stylesheet: Option<Spanned<String>>,
}

impl RawManifest {
    /// The manifest of the raw manifest, which `Manifest::parse` read from `text`, the text of
    /// the lines of its places.
    fn validate(self, text: &str, default_name: &str) -> Result<Manifest, ManifestError> {
        let name = match self.project.name {
            None => default_name.to_owned(),
            Some(name) if name.get_ref().is_empty() => {
                return Err(ManifestError {
                    message: "the name of the project is empty".into(),
                    range: Some(name.span()),
                    line: None,
                });
            }
            Some(name) => name.into_inner(),
        };
        let mut manifest = Manifest::new(name);
        manifest.npm = self.npm;
        let mut outputs = std::collections::HashSet::new();
        let safe = |path: &str| {
            path.split('/').all(|s| {
                !s.is_empty() && !s.starts_with('.') && !s.contains([':', '?', '#', '%', '\\'])
            })
        };
        for (name, target) in &self.wasm.build {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                || !safe(&target.manifest)
                || target.manifest.rsplit('/').next() != Some("Cargo.toml")
                || !safe(&target.output)
                || managed(&target.output)
                || !target.output.ends_with(".wasm")
                || !outputs.insert(target.output.to_ascii_lowercase())
            {
                return Err(ManifestError{message:format!("Invalid [wasm.build.{name}]. Expected a project Cargo.toml and unique local .wasm output"),range:None,line:None});
            }
        }
        manifest.wasm = self.wasm;
        if let Some(format) = self.project.format {
            if *format.get_ref() != FORMAT {
                return Err(ManifestError {
                    message: format!(
                        "the project format {} is not one that this avenger reads, which is {FORMAT}",
                        format.get_ref()
                    ),
                    range: Some(format.span()),
                    line: None,
                });
            }
        }
        if let Some(root) = self.data.root {
            manifest.data.root = relative(&root, "project")?;
        }
        if let Some(root) = self.images.root {
            let path = relative(&root, "project")?;
            if path.is_empty()
                || path.contains(':')
                || path.split('/').any(|name| name.starts_with('.'))
            {
                return Err(ManifestError {
                    message: "the image root must be a visible directory inside the project".into(),
                    range: Some(root.span()),
                    line: None,
                });
            }
            manifest.images.root = path;
        }
        if let Some(root) = self.style.root {
            manifest.style.root = relative(&root, "project")?;
        }
        if let Some(stylesheet) = self.style.stylesheet {
            let path = relative(&stylesheet, "styles")?;
            if path.is_empty() {
                return Err(ManifestError {
                    message: "the entry stylesheet is a file, not the styles root".into(),
                    range: Some(stylesheet.span()),
                    line: None,
                });
            }
            manifest.style = StyleSection {
                stylesheet: path,
                range: Some(stylesheet.span()),
                line: Some(line_of(text, stylesheet.span().start)),
                ..manifest.style
            };
        }
        if let Some(root) = self.modules.root {
            let path = relative(&root, "project")?;
            if path.is_empty() {
                return Err(ManifestError {
                    message: "the modules root is a directory under the project's root, not the root, whose scripts would all be modules".into(),
                    range: Some(root.span()),
                    line: None,
                });
            }
            manifest.modules.root = path;
        }
        for directory in [
            &manifest.data.root,
            &manifest.modules.root,
            &manifest.images.root,
            &manifest.style.root,
        ] {
            if managed(directory) {
                return Err(ManifestError {
                    message: format!("{VENDOR} is reserved for managed JavaScript modules"),
                    range: None,
                    line: None,
                });
            }
        }
        Ok(manifest)
    }
}

#[test]
fn npm_vendor_policy() {
    assert!(!Manifest::parse("").unwrap().npm.vendor);
    assert!(Manifest::parse("[npm]\nvendor=true").unwrap().npm.vendor);
    for bad in [
        "[npm]\nvendor='yes'",
        "[npm]\nunknown=true",
        "[data]\nroot='vendor/avenger/jsdelivr/sub'",
    ] {
        assert!(Manifest::parse(bad).is_err());
    }
    assert!(Manifest::parse("[data]\nroot='vendor'").is_ok());
    assert!(!managed("vendor/avenger/jsdelivr2"));
}

/// The path `path` relative to its base, as [`crate::path::relative`] reads it, and
/// the empty path for the root itself. A path that is not relative to the root is an error.
fn relative(path: &Spanned<String>, base: &str) -> Result<String, ManifestError> {
    let text = path.get_ref();
    crate::path::relative(text).ok_or_else(|| ManifestError {
        message: format!("'{text}' is not a path relative to the {base} root"),
        range: Some(path.span()),
        line: None,
    })
}
