//! Walk a validated component without invoking any core start function.

use super::{Checked, Function, Interface, Type};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use wasmparser::{
    component_types::{
        ComponentAnyTypeId, ComponentDefinedType as Defined, ComponentEntityType as Entity,
        ComponentValType as Value,
    },
    types::Types,
    CanonicalFunction, CanonicalOption, ComponentAlias, ComponentExternalKind as Kind,
    ComponentInstance, ComponentOuterAliasKind as Outer, ComponentTypeRef, Instance, Parser,
    Payload, PrimitiveValType as Primitive, Validator, WasmFeatures,
};

const DEPTH: usize = 32;
const NODES: usize = 1024;

/// Inspect immutable bytes. This checks the portable subset before either host
/// compiles anything, including modules reachable only through unused exports.
pub fn inspect(bytes: impl Into<Arc<[u8]>>) -> Result<Checked> {
    let bytes = bytes.into();
    ensure!(
        Parser::is_component(&bytes),
        "Expected a WebAssembly component. Check the guest linker and use the finished component file"
    );
    let features = WasmFeatures::WASM2 | WasmFeatures::COMPONENT_MODEL | WasmFeatures::EXCEPTIONS;
    let types = Validator::new_with_features(features)
        .validate_all(&bytes)
        .map_err(|e| anyhow::anyhow!("Invalid or unsupported Wasm component: {e}"))?;
    let mut reader = Reader {
        types: &types,
        functions: BTreeMap::new(),
        remaining: 65536,
        names: 8 << 20,
    };
    reader.walk(&bytes)?;
    let interface = Interface {
        digest: Sha256::digest(&bytes).into(),
        functions: reader.functions,
    };
    Ok(Checked { interface, bytes })
}

struct Reader<'a> {
    types: &'a Types,
    functions: BTreeMap<String, Function>,
    remaining: usize,
    names: usize,
}

fn primitive(p: Primitive) -> Result<Type> {
    Ok(match p {
        Primitive::Bool => Type::Bool,
        Primitive::S32 => Type::S32,
        Primitive::S64 => Type::S64,
        Primitive::U8 => Type::U8,
        Primitive::U32 => Type::U32,
        Primitive::U64 => Type::U64,
        Primitive::F64 => Type::F64,
        Primitive::String => Type::String,
        _ => bail!("Unsupported WIT primitive {p}"),
    })
}

impl Reader<'_> {
    fn shape(&mut self, value: Value, depth: usize, left: &mut usize) -> Result<Type> {
        ensure!(depth < DEPTH && *left > 0, "WIT signature is too complex");
        *left -= 1;
        let id = match value {
            Value::Primitive(p) => return primitive(p),
            Value::Type(t) => t,
        };
        let mut child = |this: &mut Self, v| this.shape(v, depth + 1, left);
        Ok(match &self.types[id] {
            Defined::Primitive(p) => primitive(*p)?,
            Defined::List { element, .. } => Type::List(Box::new(child(self, *element)?)),
            Defined::Option { ty, .. } => Type::Option(Box::new(child(self, *ty)?)),
            Defined::Record(record) => {
                let mut fields = vec![];
                for (key, v) in &record.fields {
                    self.name(key.as_str())?;
                    fields.push((key.as_str().to_owned(), child(self, *v)?));
                }
                Type::Record(fields)
            }
            Defined::Result { ok, err, .. } => Type::Result {
                ok: ok.map(|t| child(self, t)).transpose()?.map(Box::new),
                err: err.map(|t| child(self, t)).transpose()?.map(Box::new),
            },
            _ => bail!("Unsupported public WIT type"),
        })
    }

    fn name(&mut self, name: &str) -> Result<()> {
        self.names = self
            .names
            .checked_sub(name.len())
            .context("Expanded WIT names too large")?;
        Ok(())
    }

    fn item(&mut self, path: &str, ty: Entity, import: bool, depth: usize) -> Result<()> {
        ensure!(depth < DEPTH, "Component interface nesting is too deep");
        let mut left = NODES;
        self.charge(1)?;
        self.name(path)?;
        match ty {
            Entity::Type {
                referenced: ComponentAnyTypeId::Defined(id),
                ..
            } => {
                self.shape(Value::Type(id), 0, &mut left)?;
            }
            Entity::Instance(id) => {
                ensure!(import || depth == 0, "Nested export {path} is unsupported");
                for (name, member) in &self.types[id].exports {
                    self.item(&format!("{path}#{name}"), member.ty, import, depth + 1)?;
                }
            }
            _ if import => {
                bail!("Unresolved import {path}. Check guest-side virtualization")
            }
            Entity::Func(id) => {
                let f = &self.types[id];
                ensure!(!f.async_, "Asynchronous export {path} is unsupported");
                let mut params = Vec::new();
                for (k, v) in f.params.iter() {
                    self.name(k.as_str())?;
                    params.push((k.as_str().to_owned(), self.shape(*v, 0, &mut left)?));
                }
                let result = f.result.map(|v| self.shape(v, 0, &mut left)).transpose()?;
                self.functions
                    .insert(path.to_owned(), Function { params, result });
            }
            _ => bail!("Unsupported public component item {path}"),
        }
        self.charge(NODES - left)
    }

    fn charge(&mut self, n: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(n)
            .context("Component public interface is too complex")?;
        Ok(())
    }

    fn walk(&mut self, bytes: &[u8]) -> Result<()> {
        let mut scopes = vec![Scope::default()];
        let mut module = false;
        for payload in Parser::new(0).parse_all(bytes) {
            let outer = scopes.len() == 1;
            let current = scopes.last_mut().context("Missing component scope")?;
            match payload? {
                Payload::ModuleSection { .. } => module = true,
                Payload::ComponentStartSection { .. } => {
                    bail!("Component-level starts are unsupported")
                }
                Payload::ComponentSection { .. } => {
                    ensure!(scopes.len() < DEPTH, "Component nesting is too deep");
                    scopes.push(Scope::default());
                }
                Payload::End(_) if module => module = false,
                Payload::End(_) if outer => return Ok(()),
                Payload::End(_) => {
                    let child = scopes.pop().context("Missing nested component")?;
                    scopes
                        .last_mut()
                        .context("Missing parent component")?
                        .components
                        .push(child.instances);
                }
                Payload::InstanceSection(section) => {
                    for entry in section {
                        if matches!(entry?, Instance::Instantiate { .. }) {
                            current.instantiate(0)?;
                        }
                    }
                }
                Payload::ComponentInstanceSection(section) => {
                    for entry in section {
                        if let ComponentInstance::Instantiate {
                            component_index, ..
                        } = entry?
                        {
                            current.instantiate(current.component(component_index)?)?;
                        }
                    }
                }
                Payload::ComponentAliasSection(section) => {
                    for entry in section {
                        match entry? {
                            ComponentAlias::Outer {
                                kind: Outer::Component,
                                count,
                                index,
                            } => {
                                let parent = scopes
                                    .iter()
                                    .rev()
                                    .nth(count as usize)
                                    .context("Unknown outer scope")?;
                                let size = parent.component(index)?;
                                scopes
                                    .last_mut()
                                    .context("Missing component")?
                                    .components
                                    .push(size);
                            }
                            ComponentAlias::InstanceExport {
                                kind: Kind::Module | Kind::Component,
                                ..
                            } => {
                                bail!("Dynamically selected modules and components are unsupported")
                            }
                            _ => {}
                        }
                    }
                }
                Payload::ComponentImportSection(section) => {
                    for entry in section {
                        let import = entry?;
                        let name = import.name.name;
                        ensure!(
                            !matches!(
                                import.ty,
                                ComponentTypeRef::Module(_) | ComponentTypeRef::Component(_)
                            ),
                            "Unsupported module or component import {name}"
                        );
                        if outer {
                            let ty = self
                                .types
                                .component_item_for_import(name)
                                .context("Missing import type")?
                                .ty;
                            self.item(name, ty, true, 0)?;
                        }
                    }
                }
                Payload::ComponentExportSection(section) => {
                    for entry in section {
                        let export = entry?;
                        let name = export.name.name;
                        if outer {
                            let ty = self
                                .types
                                .component_item_for_export(name)
                                .context("Missing export type")?
                                .ty;
                            self.item(name, ty, false, 0)
                                .with_context(|| format!("Unsupported component export {name}"))?;
                        }
                        // An export also appends the component to its index space.
                        if export.kind == Kind::Component {
                            current.components.push(current.component(export.index)?);
                        }
                    }
                }
                Payload::ComponentCanonicalSection(section) => {
                    for entry in section {
                        match entry? {
                            CanonicalFunction::Lift { options, .. }
                            | CanonicalFunction::Lower { options, .. } => {
                                for option in options.iter() {
                                    ensure!(
                                        matches!(
                                            option,
                                            CanonicalOption::UTF8
                                                | CanonicalOption::Memory(_)
                                                | CanonicalOption::Realloc(_)
                                                | CanonicalOption::PostReturn(_)
                                        ),
                                        "Unsupported canonical option {option:?}"
                                    );
                                }
                            }
                            CanonicalFunction::ResourceNew { .. }
                            | CanonicalFunction::ResourceRep { .. }
                            | CanonicalFunction::ResourceDrop { .. } => {}
                            _ => bail!("Unsupported canonical operation"),
                        }
                    }
                }
                _ => {}
            }
        }
        bail!("Missing component end")
    }
}

// Bound the expanded graph before compilation. Each component definition
// records how many nested instances one instantiation would create.
#[derive(Default)]
struct Scope {
    components: Vec<u32>,
    instances: u32,
}

impl Scope {
    fn component(&self, index: u32) -> Result<u32> {
        self.components
            .get(index as usize)
            .copied()
            .context("Unknown component index")
    }

    fn instantiate(&mut self, nested: u32) -> Result<()> {
        self.instances += 1 + nested;
        ensure!(
            self.instances <= 65536,
            "Component instantiation graph is too large"
        );
        Ok(())
    }
}
