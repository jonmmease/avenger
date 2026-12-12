//! A position of a file, `PATH:LINE:COLUMN`, as the commands of positions take it: `docs --at`,
//! `complete`, and `signature`. Lines and columns start at 1, and a column counts characters, as
//! the diagnostics print them. A script, a data script, or a module of a project is a file of its
//! project's analysis, a position of a Quarto document is in the `{avenger-sql}` cell that holds
//! it.

use avenger_sql_language::{Document, Offset};
use avenger_sql_project::qmd::Qmd;
use lsp_types::Position;
use std::path::{Path, PathBuf};

use crate::{
    lsp::convert::{Encoding, LineIndex, Place},
    project::{open, read_chart_files, Opened},
};

/// The document and the offset of a position.
pub(crate) struct At {
    opened: Opened,
    path: String,
    /// The text of the file on disk, and for a document, the document.
    text: String,
    document: Option<Qmd>,
    /// The offset in the document.
    pub offset: Offset,
}

impl At {
    /// The position `at`, `PATH:LINE:COLUMN`, of a file.
    pub async fn resolve(at: &str) -> Result<At, String> {
        let usage = || format!("`{at}`: a position is `PATH:LINE:COLUMN`, from 1");
        let mut parts = at.rsplitn(3, ':');
        let (column, line, path) = (parts.next(), parts.next(), parts.next());
        let (Some(column), Some(line), Some(path)) = (column, line, path) else {
            return Err(usage());
        };
        let number = |text: &str| text.parse::<u32>().ok().filter(|n| *n >= 1);
        let (Some(line), Some(column)) = (number(line), number(column)) else {
            return Err(usage());
        };
        let position = Position::new(line - 1, column - 1);
        let file = std::fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
        let text = std::fs::read_to_string(&file).map_err(|error| format!("{path}: {error}"))?;
        let mut opened = open(Some(&file)).await?;
        let relative = relative(&opened.root, &file);
        read_chart_files(&mut opened.analysis, &opened.loader, &relative).await?;
        let (document, offset) = match opened.analysis.qmd(&relative) {
            Some(qmd) => (Some(qmd.clone()), in_cell(qmd, position, path)?),
            None if opened.analysis.project().document(&relative).is_some() => (
                None,
                LineIndex::new(&text, Encoding::Utf32).offset(position),
            ),
            None => {
                return Err(format!(
                    "{path}: not a script, module or document of the project"
                ))
            }
        };
        Ok(At {
            opened,
            path: relative,
            text,
            document,
            offset,
        })
    }

    /// The document of the position.
    pub fn document(&self) -> &Document {
        self.opened
            .analysis
            .project()
            .document(&self.path)
            .expect("the document of the position")
    }

    pub fn hover(&self) -> Option<avenger_sql_language::Hover> {
        self.opened
            .analysis
            .project()
            .hover(&self.path, self.offset)
    }

    pub fn completions(&self) -> avenger_sql_language::Completions {
        self.opened
            .analysis
            .project()
            .completions(&self.path, self.offset)
    }

    pub fn signature_help(&self) -> Option<avenger_sql_language::SignatureHelp> {
        self.opened
            .analysis
            .project()
            .signature_help(&self.path, self.offset)
    }

    /// The line and the column, from 1, of the offset `offset` of the document.
    pub fn line_column(&self, offset: Offset) -> (u32, u32) {
        let place = Place::new(&self.text, self.document.as_ref(), Encoding::Utf32);
        let position = place.position(usize::from(offset));
        (position.line + 1, position.character + 1)
    }
}

/// The offset in the script of the cells of `qmd` of `position`, or the error of a position of
/// the file `path` outside every cell of the script.
fn in_cell(qmd: &Qmd, position: Position, path: &str) -> Result<Offset, String> {
    let offset = usize::from(LineIndex::new(&qmd.text, Encoding::Utf32).offset(position));
    match qmd.script.to_script(offset) {
        Some(offset) => Ok(Offset::from(offset as u32)),
        None => Err(format!(
            "{path}:{}:{}: not in an `{{avenger-sql}}` cell",
            position.line + 1,
            position.character + 1
        )),
    }
}

/// The path of `file` relative to `root`, with `/`.
fn relative(root: &Path, file: &Path) -> String {
    let relative: PathBuf = file.strip_prefix(root).unwrap_or(file).to_path_buf();
    relative.to_string_lossy().replace('\\', "/")
}
