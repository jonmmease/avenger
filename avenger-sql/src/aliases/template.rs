//! A cached declaration uses local, positional slots. Applying a template
//! replaces each slot once, even when caller and callee use the same names.
use super::*;
use crate::library::Ty;
use avenger_sql_syntax::{SyntaxKind, TextRange};
use std::{collections::BTreeMap, rc::Rc};

/// Normalize a default-value AST node to a single-line display string, skipping comments
/// and collapsing inter-token whitespace while preserving literal token contents verbatim.
pub fn normalize_default_text(node: &SyntaxNode) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for elem in node.descendants_with_tokens() {
        let Some(token) = elem.into_token() else {
            continue;
        };
        match token.kind() {
            SyntaxKind::COMMENT | SyntaxKind::WHITESPACE => {
                if !out.is_empty() {
                    pending_space = true;
                }
            }
            _ => {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push_str(token.text());
            }
        }
    }
    out
}

/// Compile-time metadata attached to a named `STRUCT<...>` field (`DEFAULT`, `OPTIONS`).
#[derive(Clone, Debug)]
pub(crate) struct FieldMeta {
    pub default: Option<ast::Expr>,
    pub options: Option<ast::Options>,
    pub description: Option<String>,
    pub module: Option<Vec<String>>,
}

/// Tree-shaped compile-time defaults aligned structurally with a `Ty`.
#[derive(Clone, Debug, Default)]
pub(crate) enum StructDefaults {
    #[default]
    None,
    Struct(Vec<(String, Option<FieldMeta>, StructDefaults)>),
    Array(Box<StructDefaults>),
    Union(Vec<StructDefaults>),
}

impl StructDefaults {
    pub(crate) fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub(crate) fn array_element(&self) -> &StructDefaults {
        match self {
            Self::Array(inner) => inner,
            _ => &Self::None,
        }
    }

    pub(crate) fn union_variant(&self, idx: usize) -> &StructDefaults {
        match self {
            Self::Union(vs) => vs.get(idx).unwrap_or(&Self::None),
            _ => &Self::None,
        }
    }

    pub(crate) fn struct_fields(&self) -> Option<&[(String, Option<FieldMeta>, StructDefaults)]> {
        match self {
            Self::Struct(fs) => Some(fs),
            _ => None,
        }
    }

    pub(crate) fn flatten_for_union(self, len: usize) -> Vec<StructDefaults> {
        match self {
            Self::Union(v) if v.len() == len => v,
            _ => vec![Self::None; len],
        }
    }

    pub(crate) fn from_union(ty: &Ty, metas: Vec<StructDefaults>) -> Self {
        if metas.iter().all(Self::is_none) {
            Self::None
        } else if matches!(ty, Ty::Union(_)) {
            Self::Union(metas)
        } else {
            metas.into_iter().next().unwrap_or_default()
        }
    }

    pub(crate) fn has_field_default(&self, idx: usize) -> bool {
        self.struct_fields()
            .and_then(|fs| fs.get(idx))
            .is_some_and(|(_, meta, _)| meta.as_ref().is_some_and(|m| m.default.is_some()))
    }

    pub(crate) fn to_braced_defaults(&self) -> crate::analysis::BracedDefaults {
        use crate::analysis::{BracedDefaults, BracedFieldDoc};
        match self {
            Self::None => BracedDefaults::None,
            Self::Array(inner) => {
                let el = inner.to_braced_defaults();
                if el.is_none() {
                    BracedDefaults::None
                } else {
                    BracedDefaults::Array(Box::new(el))
                }
            }
            Self::Union(vs) => {
                let mapped: Vec<_> = vs.iter().map(Self::to_braced_defaults).collect();
                if mapped.iter().all(BracedDefaults::is_none) {
                    BracedDefaults::None
                } else {
                    BracedDefaults::Union(mapped)
                }
            }
            Self::Struct(fs) => {
                let mut any = false;
                let out = fs
                    .iter()
                    .map(|(name, meta, child)| {
                        let doc = meta.as_ref().and_then(|m| {
                            let default = m
                                .default
                                .as_ref()
                                .map(|e| normalize_default_text(e.syntax()));
                            let description = m.description.clone();
                            (default.is_some() || description.is_some()).then_some(BracedFieldDoc {
                                default,
                                description,
                            })
                        });
                        let child_defs = child.to_braced_defaults();
                        if doc.is_some() || !child_defs.is_none() {
                            any = true;
                        }
                        (name.clone(), doc, child_defs)
                    })
                    .collect();
                if any {
                    BracedDefaults::Struct(out)
                } else {
                    BracedDefaults::None
                }
            }
        }
    }
}

#[derive(Clone)]
struct Shape(Rc<Node>);

struct Node {
    kind: Kind,
    size: usize,
    depth: usize,
    open: bool,
}

enum Kind {
    Slot(usize),
    Leaf(Ty),
    ClosedUnion(Ty, Vec<StructDefaults>),
    Array(Shape),
    Struct(Vec<(String, Shape, Option<FieldMeta>)>),
    OpenStruct(Vec<(String, Shape)>),
    Union(Vec<Shape>),
}

fn limit(at: TextRange) -> TypeError {
    TypeError::new(at, "Expanded type alias is too large")
}

impl Shape {
    // Shared children cost their full expanded size on each occurrence.
    // No owned Ty or Arrow tree is built until these checks pass.
    fn new(kind: Kind, at: TextRange) -> Result<Self> {
        let mut size = 1;
        let mut depth = 0;
        let mut open = matches!(kind, Kind::Slot(_));
        let mut include = |s: &Self| {
            size += s.0.size;
            depth = depth.max(s.0.depth + 1);
            open |= s.0.open;
        };
        match &kind {
            Kind::Array(t) => {
                if matches!(t.0.kind, Kind::Array(_)) {
                    return Err(TypeError::new(
                        at,
                        "an array can't hold arrays, as in GoogleSQL",
                    ));
                }
                include(t);
            }
            Kind::Struct(fields) => {
                for (_, t, _) in fields {
                    include(t);
                }
            }
            Kind::OpenStruct(fields) => {
                for (_, t) in fields {
                    include(t);
                }
            }
            Kind::Union(variants) => {
                for t in variants {
                    include(t);
                }
            }
            _ => {}
        }
        if depth > MAX_TYPE_DEPTH || size > MAX_TYPE_NODES {
            return Err(limit(at));
        }
        if let Kind::Union(variants) = &kind {
            if variants.is_empty() {
                return Err(TypeError::new(
                    at,
                    "Union type requires at least one alternative",
                ));
            }
            if variants.iter().any(Shape::contains_open_struct) {
                return Err(TypeError::new(
                    at,
                    "Union type cannot contain an open STRUCT<..., ...> bound",
                ));
            }
            if !open {
                let items: Vec<(Ty, StructDefaults)> = variants
                    .iter()
                    .map(|v| (v.lower(&[]), v.defaults()))
                    .collect();
                let (canonical, metas) =
                    Ty::union_with_meta(items, StructDefaults::flatten_for_union)
                        .map_err(|msg| TypeError::new(at, msg))?;
                let next_kind = if metas.iter().all(StructDefaults::is_none) {
                    Kind::Leaf(canonical)
                } else {
                    Kind::ClosedUnion(canonical, metas)
                };
                return Ok(Self(Rc::new(Node {
                    kind: next_kind,
                    size,
                    depth,
                    open: false,
                })));
            }
        }
        Ok(Self(Rc::new(Node {
            kind,
            size,
            depth,
            open,
        })))
    }

    fn apply(&self, args: &[Shape], at: TextRange) -> Result<Self> {
        if !self.0.open {
            return Ok(self.clone());
        }
        let kind = match &self.0.kind {
            Kind::Slot(i) => return Ok(args[*i].clone()),
            Kind::Array(t) => Kind::Array(t.apply(args, at)?),
            Kind::Struct(fields) => Kind::Struct(
                fields
                    .iter()
                    .map(|(name, t, meta)| Ok((name.clone(), t.apply(args, at)?, meta.clone())))
                    .collect::<Result<_>>()?,
            ),
            Kind::OpenStruct(fields) => Kind::OpenStruct(
                fields
                    .iter()
                    .map(|(name, t)| Ok((name.clone(), t.apply(args, at)?)))
                    .collect::<Result<_>>()?,
            ),
            Kind::Union(variants) => Kind::Union(
                variants
                    .iter()
                    .map(|t| t.apply(args, at))
                    .collect::<Result<_>>()?,
            ),
            Kind::Leaf(_) | Kind::ClosedUnion(..) => unreachable!(),
        };
        Self::new(kind, at)
    }

    fn lower(&self, names: &[&String]) -> Ty {
        match &self.0.kind {
            Kind::Slot(i) => Ty::Var(names[*i].clone()),
            Kind::Leaf(t) | Kind::ClosedUnion(t, _) => t.clone(),
            Kind::Array(t) => Ty::Array(Box::new(t.lower(names))),
            Kind::Struct(fields) => Ty::Struct(
                fields
                    .iter()
                    .map(|(name, t, _)| (name.clone(), t.lower(names)))
                    .collect(),
            ),
            Kind::OpenStruct(fields) => Ty::OpenStruct(
                fields
                    .iter()
                    .map(|(name, t)| (name.clone(), t.lower(names)))
                    .collect(),
            ),
            Kind::Union(variants) => {
                let lowered: Vec<Ty> = variants.iter().map(|t| t.lower(names)).collect();
                Ty::union(lowered).expect("open union lowering cannot fail")
            }
        }
    }

    fn contains_open_struct(&self) -> bool {
        match &self.0.kind {
            Kind::OpenStruct(_) => true,
            Kind::Leaf(t) | Kind::ClosedUnion(t, _) => t.contains_open_struct(),
            Kind::Array(t) => t.contains_open_struct(),
            Kind::Struct(fields) => fields.iter().any(|(_, t, _)| t.contains_open_struct()),
            Kind::Union(variants) => variants.iter().any(Shape::contains_open_struct),
            Kind::Slot(_) => false,
        }
    }

    fn defaults(&self) -> StructDefaults {
        match &self.0.kind {
            Kind::Slot(_) | Kind::Leaf(_) | Kind::OpenStruct(_) => StructDefaults::None,
            Kind::Array(t) => {
                let inner = t.defaults();
                if inner.is_none() {
                    StructDefaults::None
                } else {
                    StructDefaults::Array(Box::new(inner))
                }
            }
            Kind::Struct(fields) => {
                let mut any = false;
                let mut out = Vec::with_capacity(fields.len());
                for (name, t, meta) in fields {
                    let child = t.defaults();
                    if meta.is_some() || !child.is_none() {
                        any = true;
                    }
                    out.push((name.clone(), meta.clone(), child));
                }
                if any {
                    StructDefaults::Struct(out)
                } else {
                    StructDefaults::None
                }
            }
            Kind::Union(variants) => {
                let ds: Vec<StructDefaults> = variants.iter().map(Shape::defaults).collect();
                if ds.iter().all(StructDefaults::is_none) {
                    StructDefaults::None
                } else {
                    StructDefaults::Union(ds)
                }
            }
            Kind::ClosedUnion(ty, defs) => {
                if defs.iter().all(StructDefaults::is_none) {
                    StructDefaults::None
                } else if matches!(ty, Ty::Union(_)) {
                    StructDefaults::Union(defs.clone())
                } else {
                    defs.first().cloned().unwrap_or_default()
                }
            }
        }
    }

    fn mark(&self, used: &mut [bool]) {
        if !self.0.open {
            return;
        }
        match &self.0.kind {
            Kind::Slot(i) => used[*i] = true,
            Kind::Struct(fields) => fields.iter().for_each(|(_, t, _)| t.mark(used)),
            Kind::OpenStruct(fields) => fields.iter().for_each(|(_, t)| t.mark(used)),
            Kind::Array(t) => t.mark(used),
            Kind::Union(variants) => variants.iter().for_each(|t| t.mark(used)),
            Kind::Leaf(_) | Kind::ClosedUnion(..) => {}
        }
    }
}

pub(super) struct Template {
    required: usize,
    defaults: Vec<Shape>,
    body: Shape,
    used: Vec<bool>,
    // A nested application can erase an argument that still needs
    // validation after substitution. It supplies no inference evidence.
    checks: Vec<Shape>,
}

#[derive(Default)]
struct Expansion {
    checks: Vec<Shape>,
    work: usize,
    // A bare slot can disappear through several nested applications.
    // Keep one availability check for that slot in the enclosing scope.
    discarded_slots: std::collections::BTreeSet<usize>,
}

impl Expansion {
    fn charge(&mut self, shape: &Shape, at: TextRange) -> Result<()> {
        self.work += shape.0.size;
        if self.work > MAX_TYPE_NODES {
            return Err(limit(at));
        }
        Ok(())
    }

    fn discarded(&mut self, shape: Shape, at: TextRange) -> Result<()> {
        if let Kind::Slot(i) = shape.0.kind {
            if !self.discarded_slots.insert(i) {
                return Ok(());
            }
        }
        self.charge(&shape, at)?;
        if shape.0.open {
            self.checks.push(shape);
        }
        Ok(())
    }
}

impl Template {
    fn instantiate(
        &self,
        mut args: Vec<Shape>,
        at: TextRange,
        expansion: &mut Expansion,
    ) -> Result<Shape> {
        let supplied = args.len();
        args.extend_from_slice(&self.defaults[args.len() - self.required..]);
        for check in &self.checks {
            expansion.discarded(check.apply(&args, at)?, at)?;
        }
        for (arg, used) in args[..supplied].iter().zip(&self.used) {
            if !used {
                expansion.discarded(arg.clone(), at)?;
            }
        }
        self.body.apply(&args, at)
    }
}

type Slots = BTreeMap<String, usize>;
struct Compiler<'a, 'm> {
    aliases: &'a Resolver<'m>,
    active: Vec<ast::CreateTypeStmt>,
    allow_open: bool,
    current_module: Option<Vec<String>>,
}

impl Compiler<'_, '_> {
    fn template(&mut self, decl: &ast::CreateTypeStmt) -> Result<Rc<Template>> {
        self.dependency(decl, 0)
    }

    // Keep the enclosing type depth when crossing a declaration boundary.
    // Independent limits on these two stacks would multiply on a cold cache.
    fn dependency(&mut self, decl: &ast::CreateTypeStmt, depth: usize) -> Result<Rc<Template>> {
        if let Some(t) = self.aliases.resolved.borrow().get(decl.syntax()) {
            return Ok(t.clone());
        }
        if let Some(start) = self.active.iter().position(|item| item == decl) {
            let path = self.active[start..]
                .iter()
                .chain([decl])
                .filter_map(|s| s.path()?.name_refs().next()?.text())
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(TypeError::new(
                decl.range(),
                format!("Circular type alias: {path}"),
            ));
        }
        if self.active.len() >= MAX_TYPE_DEPTH {
            return Err(TypeError::new(
                self.active[0].range(),
                "Type alias chain is too deep",
            ));
        }
        self.active.push(decl.clone());
        let prev_open = std::mem::replace(&mut self.allow_open, false);
        let result = self.compile(decl, depth);
        self.allow_open = prev_open;
        self.active.pop();
        let template = Rc::new(result?);
        self.aliases
            .resolved
            .borrow_mut()
            .insert(decl.syntax().clone(), template.clone());
        Ok(template)
    }

    fn compile(&mut self, decl: &ast::CreateTypeStmt, depth: usize) -> Result<Template> {
        let params: Vec<_> = decl
            .alias_param_list()
            .into_iter()
            .flat_map(|l| l.alias_params())
            .collect();
        let mut slots = Slots::new();
        let mut required = 0;
        for (i, p) in params.iter().enumerate() {
            let name = p
                .name()
                .and_then(|n| n.text())
                .unwrap_or_default()
                .to_ascii_uppercase();
            if reserved(&name) {
                return Err(TypeError::new(
                    p.range(),
                    format!("{name} is reserved as a type name"),
                ));
            }
            if slots.insert(name.clone(), i).is_some() {
                return Err(TypeError::new(
                    p.range(),
                    format!("Duplicate type parameter {name}"),
                ));
            }
            if p.ty().is_none() {
                if required != i {
                    return Err(TypeError::new(
                        p.range(),
                        "Required type parameters must precede defaults",
                    ));
                }
                required += 1;
            }
        }
        let mut expansion = Expansion::default();
        let mut defaults = Vec::new();
        for ty in params.iter().filter_map(|p| p.ty()) {
            let default = self.expand(&ty, &slots, true, &mut expansion, depth)?;
            expansion.charge(&default, ty.range())?;
            defaults.push(default);
        }
        let ty = decl
            .ty()
            .ok_or_else(|| TypeError::new(decl.range(), "A type alias requires a type"))?;
        let body = self.expand(&ty, &slots, false, &mut expansion, depth)?;
        let mut used = vec![false; slots.len()];
        body.mark(&mut used);
        for check in &expansion.checks {
            check.mark(&mut used);
        }
        let template = Template {
            required,
            defaults,
            body,
            used,
            checks: expansion.checks,
        };
        // Optional defaults must work even when no caller uses them.
        if !template.defaults.is_empty() {
            let args = (0..required)
                .map(|i| Shape::new(Kind::Slot(i), ty.range()))
                .collect::<Result<_>>()?;
            template.instantiate(args, ty.range(), &mut Expansion::default())?;
        }
        Ok(template)
    }

    fn expand(
        &mut self,
        ty: &ast::Type,
        slots: &Slots,
        default: bool,
        work: &mut Expansion,
        depth: usize,
    ) -> Result<Shape> {
        Ok(self.expand_with_name(ty, slots, default, work, depth)?.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_struct_entries(
        &mut self,
        entries: impl Iterator<Item = ast::StructEntry>,
        is_open: bool,
        allow_open: bool,
        range: TextRange,
        slots: &Slots,
        default: bool,
        work: &mut Expansion,
        depth: usize,
    ) -> Result<Kind> {
        let mut siblings = 0usize;
        let mut fields: Vec<(String, Shape, Option<FieldMeta>)> = Vec::new();
        let mut check_duplicates = is_open;
        let mut push_field =
            |name: String, shape: Shape, meta: Option<FieldMeta>, at: TextRange| -> Result<()> {
                if is_open && name.is_empty() {
                    return Err(TypeError::new(
                        at,
                        "Every field in an open STRUCT<..., ...> bound must have a name",
                    ));
                }
                siblings += shape.0.size;
                if siblings > MAX_TYPE_NODES {
                    return Err(limit(range));
                }
                fields.push((name, shape, meta));
                Ok(())
            };
        for entry in entries {
            match entry {
                ast::StructEntry::StructField(f) => {
                    let child_ty = f
                        .ty()
                        .ok_or_else(|| TypeError::new(f.range(), "Expected a type"))?;
                    let prev = std::mem::replace(&mut self.allow_open, allow_open);
                    let expanded =
                        self.expand_with_name(&child_ty, slots, default, work, depth + 1);
                    self.allow_open = prev;
                    let (shape, projected) = expanded?;
                    let explicit = f.name().and_then(|n| n.text()).filter(|n| !n.is_empty());
                    let name = match (explicit, projected) {
                        (Some(name), _) => name,
                        (None, Some(name)) => {
                            check_duplicates = true;
                            name
                        }
                        (None, None) => String::new(),
                    };
                    let meta = (f.expr().is_some() || f.options().is_some()).then(|| {
                        let options = f.options();
                        let description = options.as_ref().and_then(|o| {
                            crate::data::description(Some(o), "a struct field", &mut Vec::new())
                        });
                        FieldMeta {
                            default: f.expr(),
                            options,
                            description,
                            module: self.current_module.clone(),
                        }
                    });
                    push_field(name, shape, meta, f.range())?;
                }
                ast::StructEntry::StructSpread(spread) => {
                    check_duplicates = true;
                    let spread_ty = spread
                        .ty()
                        .ok_or_else(|| TypeError::new(spread.range(), "Expected a struct type"))?;
                    let prev = std::mem::replace(&mut self.allow_open, false);
                    let target = self.expand(&spread_ty, slots, default, work, depth + 1);
                    self.allow_open = prev;
                    let target = target?;
                    let source_fields = match &target.0.kind {
                        Kind::Struct(fs) => fs,
                        Kind::Slot(_) => {
                            return Err(TypeError::new(
                                spread.range(),
                                "Cannot expand fields of a type parameter",
                            ));
                        }
                        Kind::Union(_)
                        | Kind::ClosedUnion(..)
                        | Kind::Leaf(Ty::Union(_)) => {
                            return Err(TypeError::new(
                                spread.range(),
                                "Cannot expand fields of a union type; only STRUCT types support `.*` expansion",
                            ));
                        }
                        _ => {
                            return Err(TypeError::new(
                                spread.range(),
                                "Cannot expand fields of a non-STRUCT type",
                            ));
                        }
                    };
                    let mut except = std::collections::HashSet::new();
                    if let Some(list) = spread.name_list() {
                        for name_ref in list.name_refs() {
                            let Some(name) = name_ref.text() else {
                                continue;
                            };
                            let key = name.to_ascii_lowercase();
                            if !except.insert(key) {
                                return Err(TypeError::new(
                                    name_ref.range(),
                                    format!("Duplicate field {name} in EXCEPT"),
                                ));
                            }
                            if !source_fields
                                .iter()
                                .any(|(fn_, _, _)| fn_.eq_ignore_ascii_case(&name))
                            {
                                return Err(TypeError::new(
                                    name_ref.range(),
                                    format!("Struct has no field named {name}"),
                                ));
                            }
                        }
                    }
                    for (name, shape, meta) in source_fields {
                        if !name.is_empty() && except.contains(&name.to_ascii_lowercase()) {
                            continue;
                        }
                        push_field(name.clone(), shape.clone(), meta.clone(), spread.range())?;
                    }
                }
            }
        }
        if check_duplicates {
            let mut seen = std::collections::HashSet::new();
            for (name, _, _) in &fields {
                if !name.is_empty() && !seen.insert(name.to_ascii_lowercase()) {
                    let message = if is_open {
                        format!("Duplicate field {name} in open STRUCT bound")
                    } else {
                        format!("Duplicate field {name} in STRUCT")
                    };
                    return Err(TypeError::new(range, message));
                }
            }
        }
        Ok(if is_open {
            Kind::OpenStruct(
                fields
                    .into_iter()
                    .map(|(n, s, _)| (n, s))
                    .collect(),
            )
        } else {
            Kind::Struct(fields)
        })
    }

    fn expand_with_name(
        &mut self,
        ty: &ast::Type,
        slots: &Slots,
        default: bool,
        work: &mut Expansion,
        depth: usize,
    ) -> Result<(Shape, Option<String>)> {
        if depth > MAX_TYPE_DEPTH {
            return Err(limit(ty.range()));
        }
        // Stop collecting siblings as soon as their combined size exceeds
        // the budget, including arguments discarded by the callee.
        let allow_open = self.allow_open;
        let mut siblings = 0;
        let mut child = |child: Option<ast::Type>, child_open: bool| -> Result<Shape> {
            let child = child.ok_or_else(|| TypeError::new(ty.range(), "Expected a type"))?;
            let prev = std::mem::replace(&mut self.allow_open, child_open);
            let shape = self.expand(&child, slots, default, work, depth + 1);
            self.allow_open = prev;
            let shape = shape?;
            siblings += shape.0.size;
            if siblings > MAX_TYPE_NODES {
                return Err(limit(ty.range()));
            }
            Ok(shape)
        };
        let kind = match ty {
            ast::Type::ArrayType(a) => Kind::Array(child(a.ty(), false)?),
            ast::Type::StructType(s) => {
                let is_open = if let Some(rest) = s.struct_rest() {
                    if !allow_open {
                        return Err(TypeError::new(
                            rest.range(),
                            "Open STRUCT<..., ...> bounds are only valid in SQL input parameters",
                        ));
                    }
                    true
                } else {
                    false
                };
                self.expand_struct_entries(
                    s.struct_entries(),
                    is_open,
                    allow_open,
                    s.range(),
                    slots,
                    default,
                    work,
                    depth,
                )?
            }
            ast::Type::RangeType(_) => {
                return Err(TypeError::new(
                    ty.range(),
                    "avenger-sql doesn't support the RANGE type",
                ))
            }
            ast::Type::LiteralType(lit) => {
                let value = lit.string_value().ok_or_else(|| {
                    TypeError::new(lit.range(), "Invalid string literal in type")
                })?;
                Kind::Leaf(Ty::StringLiteral(value))
            }
            ast::Type::UnionType(u) => {
                let members = u
                    .types()
                    .map(|member| child(Some(member), false))
                    .collect::<Result<Vec<_>>>()?;
                Kind::Union(members)
            }
            ast::Type::NamedType(n) => {
                let parts: Vec<_> = n.name_refs().filter_map(|r| r.text()).collect();
                let first_upper = parts.first().map(|s| s.to_ascii_uppercase());
                let single = parts.len() == 1 && n.field_path().is_none();
                if n.type_params().is_some()
                    || n.interval_kw().is_some()
                    || (single && first_upper.as_deref().is_some_and(reserved))
                {
                    let field = types::named_type(n)?;
                    Kind::Leaf(
                        Ty::of_field(&field)
                            .ok_or_else(|| TypeError::new(n.range(), "Unsupported SQL type"))?,
                    )
                } else if single
                    && first_upper
                        .as_ref()
                        .and_then(|key| slots.get(key))
                        .is_some()
                {
                    let slot = slots[first_upper.as_ref().unwrap()];
                    if default {
                        return Err(TypeError::new(
                            n.range(),
                            "A type default must be concrete and cannot reference a parameter",
                        ));
                    }
                    if let Some(args) = n.type_args() {
                        return Err(TypeError::new(
                            args.range(),
                            "A type parameter cannot take type arguments",
                        ));
                    }
                    Kind::Slot(slot)
                } else {
                    let args = n
                        .type_args()
                        .into_iter()
                        .flat_map(|list| list.types())
                        .map(|t| child(Some(t), false))
                        .collect::<Result<Vec<_>>>()?;
                    let resolved = match self.aliases.resolve_named(n) {
                        Ok(resolved) => resolved,
                        Err(_)
                            if !single
                                && (parts.len() == 1 || n.type_args().is_none())
                                && first_upper
                                    .as_ref()
                                    .is_some_and(|key| slots.contains_key(key)) =>
                        {
                            return Err(TypeError::new(
                                n.range(),
                                format!(
                                    "Cannot access field on type parameter {}",
                                    parts.first().map(String::as_str).unwrap_or_default()
                                ),
                            ));
                        }
                        Err(err) => return Err(err),
                    };
                    let binding = resolved.binding;
                    let prefix_len = resolved.prefix_len;
                    let field_path = resolved.fields;
                    let prev_module = self.current_module.clone();
                    self.current_module = binding.module.clone().or(prev_module.clone());
                    let dep_res = self.dependency(&binding.decl, depth + 1);
                    self.current_module = prev_module;
                    let template = dep_res.map_err(|mut e| {
                        if let Some(module) = &binding.module {
                            e.message = format!(
                                "In {}.{}: {}",
                                module.join("."),
                                binding.name().unwrap_or_default(),
                                e.message
                            );
                            e.range = n.range();
                        } else if self.active.contains(&binding.decl) {
                            e.range = n.range();
                        }
                        e
                    })?;
                    let min = template.required;
                    let max = template.used.len();
                    let at = n.type_args().map_or(n.range(), |args| args.range());
                    if !(min..=max).contains(&args.len()) {
                        let path = parts[..prefix_len].join(".");
                        let expected = if min == max {
                            min.to_string()
                        } else {
                            format!("{min} to {max}")
                        };
                        return Err(TypeError::new(
                            at,
                            format!(
                                "{path} expects {expected} type arguments, got {}",
                                args.len()
                            ),
                        ));
                    }
                    let mut shape = template.instantiate(args, at, work)?;
                    let mut projected_name = None;
                    for (field_name, field_range) in field_path {
                        let Kind::Struct(fields) = &shape.0.kind else {
                            return Err(TypeError::new(
                                field_range,
                                format!("Cannot access field {field_name} on non-STRUCT type"),
                            ));
                        };
                        let mut matches = fields
                            .iter()
                            .filter(|(fn_, _, _)| fn_.eq_ignore_ascii_case(&field_name));
                        let Some((canonical, next, _meta)) = matches.next() else {
                            return Err(TypeError::new(
                                field_range,
                                format!("Struct has no field named {field_name}"),
                            ));
                        };
                        if matches.next().is_some() {
                            return Err(TypeError::new(
                                field_range,
                                format!("Field name {field_name} is ambiguous"),
                            ));
                        }
                        projected_name = Some(canonical.clone());
                        shape = next.clone();
                    }
                    return Ok((shape, projected_name));
                }
            }
        };
        Ok((Shape::new(kind, ty.range())?, None))
    }
}

impl Resolver<'_> {
    fn compiler(&self) -> Compiler<'_, '_> {
        Compiler {
            aliases: self,
            active: vec![],
            allow_open: false,
            current_module: None,
        }
    }

    // Function variables enter an application as fresh slots. Only the
    // resulting shape contributes evidence. Erased arguments are checked
    // independently once the variables they read become concrete.
    pub(crate) fn pattern(&self, ty: &ast::Type, names: &[&String]) -> Result<(Ty, Vec<Ty>)> {
        let (ty, _, checks) = self.pattern_with_open_and_defaults(ty, names, false)?;
        Ok((ty, checks))
    }

    pub(crate) fn pattern_with_defaults(
        &self,
        ty: &ast::Type,
        names: &[&String],
    ) -> Result<(Ty, StructDefaults, Vec<Ty>)> {
        self.pattern_with_open_and_defaults(ty, names, false)
    }

    pub(crate) fn struct_entries_with_defaults(
        &self,
        entries: impl Iterator<Item = ast::StructEntry>,
        range: TextRange,
        names: &[&String],
    ) -> Result<(Ty, StructDefaults, Vec<Ty>)> {
        let slots = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.to_ascii_uppercase(), i))
            .collect();
        let mut expansion = Expansion::default();
        let mut compiler = self.compiler();
        let kind = compiler.expand_struct_entries(
            entries,
            false,
            false,
            range,
            &slots,
            false,
            &mut expansion,
            0,
        )?;
        let shape = Shape::new(kind, range)?;
        Ok((
            shape.lower(names),
            shape.defaults(),
            expansion.checks.iter().map(|t| t.lower(names)).collect(),
        ))
    }

    pub(crate) fn open_pattern_with_defaults(
        &self,
        ty: &ast::Type,
        names: &[&String],
    ) -> Result<(Ty, StructDefaults, Vec<Ty>)> {
        self.pattern_with_open_and_defaults(ty, names, true)
    }

    fn pattern_with_open_and_defaults(
        &self,
        ty: &ast::Type,
        names: &[&String],
        allow_open: bool,
    ) -> Result<(Ty, StructDefaults, Vec<Ty>)> {
        let slots = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.to_ascii_uppercase(), i))
            .collect();
        let mut expansion = Expansion::default();
        let mut compiler = self.compiler();
        compiler.allow_open = allow_open;
        let shape = compiler.expand(ty, &slots, false, &mut expansion, 0)?;
        Ok((
            shape.lower(names),
            shape.defaults(),
            expansion.checks.iter().map(|t| t.lower(names)).collect(),
        ))
    }

    /// A nullable field without a name of the type `ty`, with its aliases expanded. The field of
    /// a `GEOMETRY` has its extension.
    pub fn resolve(&self, ty: &ast::Type) -> Result<Field> {
        let (field, _) = self.resolve_with_defaults(ty)?;
        Ok(field)
    }

    pub(crate) fn resolve_with_defaults(&self, ty: &ast::Type) -> Result<(Field, StructDefaults)> {
        let shape =
            self.compiler()
                .expand(ty, &Slots::new(), false, &mut Expansion::default(), 0)?;
        Ok((shape.lower(&[]).field(""), shape.defaults()))
    }

    // Only declarations usable by their bare name have a concrete default shape.
    pub fn declaration(&self, decl: &ast::CreateTypeStmt) -> Option<Field> {
        self.declaration_with_defaults(decl).map(|(f, _)| f)
    }

    pub(super) fn declaration_with_defaults(
        &self,
        decl: &ast::CreateTypeStmt,
    ) -> Option<(Field, StructDefaults)> {
        let t = self.compiler().template(decl).ok()?;
        if t.required != 0 {
            return None;
        }
        let shape = t
            .instantiate(vec![], decl.range(), &mut Expansion::default())
            .ok()?;
        Some((shape.lower(&[]).field(""), shape.defaults()))
    }

    pub(crate) fn template_body_with_defaults(
        &self,
        decl: &ast::CreateTypeStmt,
    ) -> Result<(Ty, StructDefaults)> {
        let names: Vec<String> = decl
            .alias_param_list()
            .into_iter()
            .flat_map(|l| l.alias_params())
            .filter_map(|p| Some(p.name()?.text()?.to_ascii_uppercase()))
            .collect();
        let name_refs: Vec<&String> = names.iter().collect();
        let template = self.compiler().template(decl)?;
        Ok((template.body.lower(&name_refs), template.body.defaults()))
    }

    pub(super) fn description(
        &self,
        decl: &ast::CreateTypeStmt,
    ) -> Option<crate::analysis::AliasTemplate> {
        let list = decl.alias_param_list()?;
        let names = list
            .alias_params()
            .filter_map(|p| p.name()?.text())
            .collect::<Vec<_>>();
        let template = self.compiler().template(decl).ok()?;
        if template.used.len() != names.len() {
            return None;
        }
        // Importers cannot refer to private aliases in the default types.
        let mut params = list
            .alias_params()
            .filter_map(|p| p.name())
            .map(|n| n.syntax().to_string())
            .collect::<Vec<_>>();
        for (param, default) in params[template.required..]
            .iter_mut()
            .zip(&template.defaults)
        {
            param.push_str(" = ");
            param.push_str(&default.lower(&[]).to_string());
        }
        Some(crate::analysis::AliasTemplate {
            parameters: format!("<{}>", params.join(", ")),
            body: template.body.lower(&names.iter().collect::<Vec<_>>()),
            defaults: template.body.defaults().to_braced_defaults(),
        })
    }

    pub(super) fn check_template(&self, decl: &ast::CreateTypeStmt) -> Result<()> {
        self.compiler().template(decl).map(drop)
    }
}
