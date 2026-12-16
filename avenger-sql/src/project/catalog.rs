//! A catalog for one generation of module and file providers.
use crate::{
    catalog::{same_path, Catalog, FilesTable, InformationSchema, Table, TableDefinition},
    data::Files,
};
use std::sync::Arc;
#[derive(Clone)]
pub struct ProjectCatalog {
    wasm: std::collections::BTreeMap<String, Result<Arc<avenger_wasm::Module>, String>>,
    wasm_bytes: usize,
    javascript: std::collections::BTreeMap<String, String>,
    tables: crate::data::ModuleTables,
    base: Arc<dyn Catalog + Send + Sync>,
    /// The tables of `INFORMATION_SCHEMA`, which a query of `avenger query` reads.
    information_schema: InformationSchema,
    files: Vec<(Files, FilesTable)>,
    modules: Vec<(Vec<String>, String)>,
}

impl ProjectCatalog {
    pub fn wasm_limit(&self) -> usize {
        (64usize << 20)
            .saturating_sub(self.wasm_bytes)
            .min(avenger_wasm::abi::MODULE_LIMIT)
    }
    pub fn insert_wasm(&mut self, path: String, bytes: Result<Vec<u8>, String>) {
        if self.wasm.contains_key(&path) {
            return;
        }
        let value = bytes.and_then(|data| {
            if data.len() > self.wasm_limit() {
                return Err("Wasm module exceeds the project or file size limit".into());
            }
            // Charge reads even when validation fails. Repeated invalid
            // binaries must not bypass the project I/O budget.
            self.wasm_bytes += data.len();
            if data.starts_with(b"version https://git-lfs.github.com/spec/") {
                return Err("Git LFS pointer. Run git lfs pull to obtain the Wasm file".into());
            }
            if let Some(m) = self
                .wasm
                .values()
                .filter_map(|v| v.as_ref().ok())
                .find(|m| m.bytes() == data)
            {
                return Ok(m.clone());
            }
            avenger_wasm::Module::parse(data.into())
                .map(Arc::new)
                .map_err(|e| e.to_string())
        });
        self.wasm.insert(path, value);
    }
    pub fn javascript_bytes(&self) -> usize {
        self.javascript.values().map(String::len).sum()
    }
    pub fn insert_javascript(&mut self, path: String, source: String) {
        self.javascript.insert(path, source);
    }
    pub fn with_module_tables(mut self, tables: crate::data::ModuleTables) -> Self {
        self.tables = tables;
        self
    }
    /// The catalog of the tables of `base` alone.
    pub fn new(base: Arc<dyn Catalog + Send + Sync>) -> ProjectCatalog {
        ProjectCatalog {
            wasm: Default::default(),
            wasm_bytes: 0,
            javascript: Default::default(),
            tables: base.module_tables(),
            base,

            information_schema: InformationSchema::default(),

            files: Vec::new(),
            modules: Vec::new(),
        }
    }
    pub fn with_information_schema(mut self, schema: InformationSchema) -> ProjectCatalog {
        self.information_schema = schema;
        self
    }
    pub fn with_files(mut self, files: Files, table: FilesTable) -> ProjectCatalog {
        self.files.push((files, table));
        self
    }

    /// Adds the module of the text `text` at the path `names`.
    pub fn with_module(mut self, names: Vec<String>, text: String) -> ProjectCatalog {
        self.modules.push((names, text));
        self
    }
}
impl Catalog for ProjectCatalog {
    fn wasm(&self, path: &str) -> Option<Result<Arc<avenger_wasm::Module>, String>> {
        self.wasm
            .get(path)
            .cloned()
            .or_else(|| self.base.wasm(path))
    }
    fn javascript(&self, path: &str) -> Option<&str> {
        self.javascript
            .get(path)
            .map(String::as_str)
            .or_else(|| self.base.javascript(path))
    }
    fn mounts(&self) -> &[crate::catalog::ModuleMount] {
        self.base.mounts()
    }
    fn module_tables(&self) -> crate::data::ModuleTables {
        self.tables.clone()
    }
    fn table(&self, names: &[String]) -> Option<Table> {
        self.base.table(names)
    }
    fn tables(&self) -> Vec<Table> {
        self.base.tables()
    }
    fn definition(&self, names: &[String]) -> Option<TableDefinition> {
        self.base.definition(names)
    }
    fn module(&self, names: &[String]) -> Option<String> {
        (self.modules.iter())
            .find(|(path, _)| same_path(path, names))
            .map(|(_, text)| text.clone())
            .or_else(|| self.base.module(names))
    }

    fn default_schema(&self) -> String {
        self.base.default_schema()
    }

    fn files(&self, files: &Files) -> Option<FilesTable> {
        (self.files.iter())
            .find(|(held, _)| held == files)
            .map(|(_, table)| table.clone())
            .or_else(|| self.base.files(files))
    }

    fn allows_qualified_reads(&self) -> bool {
        !self.information_schema.tables.is_empty()
    }
    fn information_schema(&self) -> InformationSchema {
        self.information_schema.clone()
    }
}
