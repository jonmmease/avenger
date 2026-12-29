//! The reads of the built-in table of events, [`super::EVENTS`]: its marks and its facets.

use std::collections::HashSet;

use avenger_chart::{events, layer::CoordKind, lump, span};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxNode, TextRange,
};
use datafusion::{
    arrow::{
        compute::can_cast_types,
        datatypes::{DataType, Field},
    },
    common::{Column, TableReference},
    functions::core::expr_fn as core,
    functions_nested::expr_fn::{array_element, array_position},
    logical_expr::{lit, try_cast, when, Expr},
};

use super::{
    expr::{literal_string, Scope},
    lifting::{self, Written},
    selection::named,
    Diagnostic, Pass,
};
use crate::library::{form::cast_to_field, union, Family, Library, Ty};

/// A struct column of the table of events, which has a field for each part of the charts that a
/// statement names in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StructColumn {
    /// The values of the keys of the instance under the pointer, by the `id` of its mark.
    Keys,
    /// The position of the pointer through the scales of a mark, by the `id` of the mark.
    Inverted,
    /// The domains of the scales of the positions of a mark, by the `id` of the mark.
    Domain,
    /// The laid-out dimensions and optional coordinate plot area of a layout or mark, by its `id`.
    Size,
    /// The key of the panel under the pointer, by the `id` of its facet.
    Facet,
}

/// A part of a script whose name is a field of a struct column: a mark or a facet of its charts,
/// by its `id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Mark,
    Facet,
}

impl Part {
    fn noun(self) -> &'static str {
        match self {
            Part::Mark => "mark",
            Part::Facet => "facet",
        }
    }
}

impl StructColumn {
    const ALL: [Self; 5] = [
        Self::Keys,
        Self::Inverted,
        Self::Domain,
        Self::Size,
        Self::Facet,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Keys => events::KEYS,
            Self::Inverted => events::INVERTED,
            Self::Domain => events::DOMAIN,
            Self::Size => events::SIZE,
            Self::Facet => events::FACET,
        }
    }

    /// The part whose name is a field of the column.
    fn part(self) -> Part {
        match self {
            Self::Keys | Self::Inverted | Self::Domain | Self::Size => Part::Mark,
            Self::Facet => Part::Facet,
        }
    }

    /// The struct column of the name `name`, without regard to case.
    pub(super) fn of(name: &str) -> Option<Self> {
        (Self::ALL.into_iter()).find(|column| column.name().eq_ignore_ascii_case(name))
    }
}

/// A mark of a script that has an `id`, whose fields a read of the events holds: the struct of
/// its keys in `keys`, and the struct of its position in `inverted`.
#[derive(Clone, Debug, PartialEq)]
pub struct EventMark {
    pub id: String,
    /// The index of the statement of the mark's call.
    pub statement: usize,
    /// The range of the call.
    pub call: TextRange,
    /// The keys of the mark, each with the type of its column.
    pub keys: Vec<(String, DataType)>,
    /// The positional channels of the mark's coordinate system, each with the type of its field
    /// of `inverted`.
    pub positions: Vec<(String, DataType)>,
}

/// The uniform Arrow type of `size.<id>` for any layout or mark.
pub fn size_type() -> DataType {
    let plot_area = DataType::Struct(
        vec![
            Field::new("width", DataType::Float64, true),
            Field::new("height", DataType::Float64, true),
        ]
        .into(),
    );
    DataType::Struct(
        vec![
            Field::new("width", DataType::Float64, true),
            Field::new("height", DataType::Float64, true),
            Field::new("pixel_ratio", DataType::Float64, true),
            Field::new("plot_area", plot_area, true),
        ]
        .into(),
    )
}

impl EventMark {
    /// The type of the field of the mark in the struct column `column` of a read of the events,
    /// `keys`, `inverted`, `domain`, or `size`, without regard to case. `None` for another name,
    /// and for the keys of a mark without keys.
    pub fn field_type(&self, column: &str) -> Option<DataType> {
        let fields = match StructColumn::of(column)? {
            StructColumn::Keys => self.keys.clone(),
            StructColumn::Inverted => self.positions.clone(),
            StructColumn::Domain => domain_fields(&self.positions),
            StructColumn::Size => return Some(size_type()),
            StructColumn::Facet => return None,
        };
        let fields: Vec<Field> = (fields.iter())
            .map(|(name, ty)| Field::new(name, ty.clone(), true))
            .collect();
        (!fields.is_empty()).then(|| DataType::Struct(fields.into()))
    }
}

/// A facet of a script that has an `id`, whose field a read of the events holds in `facet`: the
/// struct of its key.
#[derive(Clone, Debug, PartialEq)]
pub struct EventFacet {
    pub id: String,
    /// The index of the statement of the facet's call.
    pub statement: usize,
    /// The range of the call.
    pub call: TextRange,
    /// The name of the column of the facet's key, and its type.
    pub key: (String, DataType),
}

impl EventFacet {
    /// The type of the field of the facet in the struct column `facet` of a read of the events:
    /// the struct of its key.
    pub fn field_type(&self) -> DataType {
        let (name, ty) = &self.key;
        DataType::Struct(vec![Field::new(name, ty.clone(), true)].into())
    }
}

/// The marks and the facets that a round of the pass recorded.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Records {
    pub marks: Vec<EventMark>,
    pub facets: Vec<EventFacet>,
    pub panels: Vec<super::selection::PanelWriter>,
}

impl Records {
    /// Whether the records hold a mark or a facet whose call `last` does not hold.
    pub(super) fn grew(&self, last: &Records) -> bool {
        let marks =
            (self.marks.iter()).any(|mark| !last.marks.iter().any(|known| known.call == mark.call));
        let facets = (self.facets.iter())
            .any(|facet| !last.facets.iter().any(|known| known.call == facet.call));
        marks || facets || self.panels.iter().any(|w| !last.panels.contains(w))
    }
}

/// The name after a struct column in a path of a statement, as `bars` in `keys.bars`.
#[derive(Clone, Debug)]
pub(super) struct Named {
    pub column: StructColumn,
    pub id: String,
    /// The range of the name of the column.
    pub column_at: TextRange,
    /// The range of the name after it.
    pub at: TextRange,
}

/// The names after the struct columns in the paths of `statement`. The column is the first name
/// of its path, or the second, after a range variable or a variable of a pattern. A path of a
/// wildcard, as `keys.bars.*`, is a path too.
pub(super) fn named_parts(statement: &SyntaxNode, active: &super::pipe_if::Active) -> Vec<Named> {
    let mut found = Vec::new();
    for path in statement
        .descendants()
        .filter_map(ast::Path::cast)
        .filter(|p| active.contains(p.syntax()))
    {
        let refs: Vec<ast::NameRef> = path.name_refs().collect();
        for place in 0..2 {
            let (Some(column), Some(id)) = (refs.get(place), refs.get(place + 1)) else {
                break;
            };
            let (Some(name), Some(id_text)) = (column.text(), id.text()) else {
                continue;
            };
            if let Some(kind) = StructColumn::of(&name) {
                found.push(Named {
                    column: kind,
                    id: id_text,
                    column_at: column.syntax().text_range(),
                    at: id.syntax().text_range(),
                });
            }
        }
    }
    found
}

/// Leaf identifiers of any `NamedType` or `Path` nodes under `node` (handling qualified paths
/// like `events.ViewportEvent` or `events.KeyEvent`).
pub(super) fn named_type_leaf_names(node: &SyntaxNode) -> Vec<String> {
    (node.descendants().filter_map(ast::NamedType::cast))
        .filter_map(|ty| ty.name_refs().last()?.text())
        .chain((node.descendants().filter_map(ast::Path::cast)).filter_map(|p| p.names()?.pop()))
        .collect()
}

/// Extract unquoted string literal values and ranges from a `Pattern`, recursively descending
/// through `OrPattern`, `AsPattern`, and `TuplePattern`.
pub(super) fn pattern_string_literals(pat: &ast::Pattern, out: &mut Vec<(String, TextRange)>) {
    match pat {
        ast::Pattern::LiteralPattern(lp) => {
            for tok in lp
                .syntax()
                .descendants_with_tokens()
                .filter_map(|e| e.into_token())
            {
                let raw = tok.text();
                if let Some(unquoted) = raw
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
                    .or_else(|| raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
                {
                    out.push((unquoted.to_string(), lp.syntax().text_range()));
                }
            }
        }
        ast::Pattern::OrPattern(or) => {
            for alt in or.patterns() {
                pattern_string_literals(&alt, out);
            }
        }
        ast::Pattern::AsPattern(ap) => {
            if let Some(inner) = ap.pattern() {
                pattern_string_literals(&inner, out);
            }
        }
        ast::Pattern::TuplePattern(tp) => {
            let mut items = tp.patterns();
            if let (Some(first), None) = (items.next(), items.next()) {
                pattern_string_literals(&first, out);
            }
        }
        _ => {}
    }
}

/// Whether `statement` holds a string literal equal to `events::types::VIEWPORT`, a pattern
/// matching `'viewport'`, or a type test/pattern naming `ViewportEvent`, in an active branch.
pub(super) fn mentions_viewport_literal(
    statement: &SyntaxNode,
    active: &super::pipe_if::Active,
) -> bool {
    let mentions_viewport_type = |node: &SyntaxNode| {
        named_type_leaf_names(node)
            .iter()
            .any(|name| name.eq_ignore_ascii_case("ViewportEvent"))
    };
    let expr_hit = statement
        .descendants()
        .filter_map(ast::Expr::cast)
        .filter(|expr| active.contains(expr.syntax()))
        .any(|expr| {
            literal_string(&expr).as_deref() == Some(events::types::VIEWPORT)
                || (matches!(expr, ast::Expr::TypeTestExpr(_))
                    && mentions_viewport_type(expr.syntax()))
        });
    if expr_hit {
        return true;
    }
    statement
        .descendants()
        .filter_map(ast::Pattern::cast)
        .filter(|pat| active.contains(pat.syntax()))
        .any(|pat| match pat {
            ast::Pattern::LiteralPattern(_) => {
                let mut lits = Vec::new();
                pattern_string_literals(&pat, &mut lits);
                lits.iter().any(|(s, _)| s == events::types::VIEWPORT)
            }
            ast::Pattern::TypePattern(tp) => mentions_viewport_type(tp.syntax()),
            ast::Pattern::StructPattern(sp) => sp
                .syntax()
                .children()
                .filter_map(ast::NamedType::cast)
                .any(|nt| mentions_viewport_type(nt.syntax())),
            _ => false,
        })
}

/// The canonical `avenger.events.Event` closed tagged-union type.
/// Matches `avenger-sql/src/library/standard/avenger/events.av.sql` identically.
pub fn event_union_ty() -> Ty {
    static TY: std::sync::LazyLock<Ty> = std::sync::LazyLock::new(|| {
        let button = Ty::string_enum(["left", "middle", "right", "back", "forward", "other"]);
        let modifiers = Ty::Struct(vec![
            ("shift".into(), Ty::Bool),
            ("alt".into(), Ty::Bool),
            ("ctrl".into(), Ty::Bool),
            ("meta".into(), Ty::Bool),
        ]);
        let variants = vec![
            Ty::Struct(vec![
                (
                    "type".into(),
                    Ty::string_enum(["mouse_down", "mouse_up", "click", "double_click"]),
                ),
                ("button".into(), button),
                ("px".into(), Ty::Float64),
                ("py".into(), Ty::Float64),
                ("modifiers".into(), modifiers.clone()),
                ("mark_id".into(), Ty::String),
                ("mark_type".into(), Ty::String),
                ("mark_role".into(), Ty::String),
                ("instance".into(), Ty::Int64),
            ]),
            Ty::Struct(vec![
                ("type".into(), Ty::StringLiteral("cursor_moved".into())),
                ("px".into(), Ty::Float64),
                ("py".into(), Ty::Float64),
                ("modifiers".into(), modifiers.clone()),
                ("mark_id".into(), Ty::String),
                ("mark_type".into(), Ty::String),
                ("mark_role".into(), Ty::String),
                ("instance".into(), Ty::Int64),
            ]),
            Ty::Struct(vec![(
                "type".into(),
                Ty::string_enum(["cursor_left", "mouse_cancel"]),
            )]),
            Ty::Struct(vec![
                ("type".into(), Ty::StringLiteral("mouse_wheel".into())),
                ("wheel_x".into(), Ty::Float64),
                ("wheel_y".into(), Ty::Float64),
                ("px".into(), Ty::Float64),
                ("py".into(), Ty::Float64),
                ("modifiers".into(), modifiers.clone()),
                ("mark_id".into(), Ty::String),
                ("mark_type".into(), Ty::String),
                ("mark_role".into(), Ty::String),
                ("instance".into(), Ty::Int64),
            ]),
            Ty::Struct(vec![
                ("type".into(), Ty::string_enum(["key_press", "key_release"])),
                ("key".into(), Ty::String),
                ("modifiers".into(), modifiers),
                ("focused".into(), Ty::String),
            ]),
            Ty::Struct(vec![
                ("type".into(), Ty::string_enum(["focus", "blur"])),
                ("mark_id".into(), Ty::String),
                ("focused".into(), Ty::String),
                ("key".into(), Ty::String),
            ]),
            Ty::Struct(vec![
                (
                    "type".into(),
                    Ty::string_enum(["activate", "input", "submit"]),
                ),
                ("mark_id".into(), Ty::String),
            ]),
            Ty::Struct(vec![
                (
                    "type".into(),
                    Ty::string_enum(["popup_open", "popup_close"]),
                ),
                ("mark_id".into(), Ty::String),
                ("session".into(), Ty::String),
            ]),
            Ty::Struct(vec![
                ("type".into(), Ty::StringLiteral("viewport".into())),
                ("mark_id".into(), Ty::String),
                ("settled".into(), Ty::Bool),
            ]),
            Ty::Struct(vec![("type".into(), Ty::StringLiteral("reload".into()))]),
        ];
        Ty::union(variants).expect("avenger.events.Event variants are distinct")
    });
    TY.clone()
}

/// The Arrow `Field` of the `event` column on `avenger.events`.
pub fn event_field() -> Field {
    static FIELD: std::sync::LazyLock<Field> =
        std::sync::LazyLock::new(|| event_union_ty().field("event"));
    FIELD.clone()
}

/// User-visible fixed columns of `avenger.events` (excluding `seq` and dynamic struct columns).
pub fn user_schema_columns() -> Vec<(String, DataType)> {
    vec![
        (events::TS.to_string(), events::timestamp()),
        (events::CONSUMED.to_string(), DataType::Boolean),
        (events::POPUP_SESSION.to_string(), DataType::Utf8View),
        ("event".to_string(), event_field().data_type().clone()),
    ]
}

/// Build the packed `avenger.events.Event` union expression over the raw log scan `qualifier`.
pub(super) fn event_union_expr(qualifier: &TableReference, mark_id: Expr, focused: Expr) -> Expr {
    use datafusion::{functions::core::expr_fn::coalesce, logical_expr::cast};
    let raw = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
    let as_view = |expr: Expr| cast(expr, DataType::Utf8View);
    let ty_col = as_view(raw(events::TYPE));
    let button = as_view(raw(events::BUTTON));
    let key = as_view(raw(events::KEY));
    let px = raw(events::PX);
    let py = raw(events::PY);
    let wheel_x = raw(events::WHEEL_X);
    let wheel_y = raw(events::WHEEL_Y);
    let mark_type = as_view(raw(events::MARK_TYPE));
    let mark_role = as_view(raw(events::MARK_ROLE));
    let instance = raw(events::INSTANCE);
    let popup_session = as_view(raw(events::POPUP_SESSION));
    let modifiers = core::named_struct(vec![
        lit("shift"),
        coalesce(vec![raw(events::SHIFT), lit(false)]),
        lit("alt"),
        coalesce(vec![raw(events::ALT), lit(false)]),
        lit("ctrl"),
        coalesce(vec![raw(events::CTRL), lit(false)]),
        lit("meta"),
        coalesce(vec![raw(events::META), lit(false)]),
    ]);

    let event_ty = event_union_ty();
    let event_field = event_ty.field("event");
    let Ty::Union(variants) = &event_ty else {
        unreachable!("event_union_ty is a union");
    };
    let tag_of = |first_type: &str| -> usize {
        variants
            .iter()
            .position(|v| match v {
                Ty::Struct(fields) => fields.iter().any(|(name, fty)| {
                    name == "type"
                        && fty
                            .string_enum_values()
                            .is_some_and(|vals| vals.contains(&first_type))
                }),
                _ => false,
            })
            .expect("variant tag exists for event type")
    };
    let variant_field = |tag: usize, field_name: &str| -> Field {
        let Ty::Struct(fields) = &variants[tag] else {
            unreachable!();
        };
        fields
            .iter()
            .find(|(n, _)| n == field_name)
            .map(|(n, t)| t.field(n))
            .expect("field exists on event variant")
    };
    let type_is = |names: &[&str]| {
        if names.len() == 1 {
            raw(events::TYPE).eq(lit(names[0]))
        } else {
            raw(events::TYPE).in_list(names.iter().map(|n| lit(*n)).collect(), false)
        }
    };
    let typed_type = |tag: usize| cast_to_field(ty_col.clone(), &variant_field(tag, "type"));

    let t_btn = tag_of(events::types::CLICK);
    let t_move = tag_of(events::types::CURSOR_MOVED);
    let t_end = tag_of(events::types::CURSOR_LEFT);
    let t_wheel = tag_of(events::types::MOUSE_WHEEL);
    let t_key = tag_of(events::types::KEY_PRESS);
    let t_focus = tag_of(events::types::FOCUS);
    let t_action = tag_of(events::types::ACTIVATE);
    let t_popup = tag_of(events::types::POPUP_OPEN);
    let t_viewport = tag_of(events::types::VIEWPORT);
    let t_reload = tag_of(events::types::RELOAD);

    let arms: Vec<(Expr, usize, Expr)> = vec![
        (
            type_is(&[
                events::types::MOUSE_DOWN,
                events::types::MOUSE_UP,
                events::types::CLICK,
                events::types::DOUBLE_CLICK,
            ]),
            t_btn,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_btn),
                lit("button"),
                cast_to_field(button, &variant_field(t_btn, "button")),
                lit("px"),
                px.clone(),
                lit("py"),
                py.clone(),
                lit("modifiers"),
                modifiers.clone(),
                lit("mark_id"),
                mark_id.clone(),
                lit("mark_type"),
                mark_type.clone(),
                lit("mark_role"),
                mark_role.clone(),
                lit("instance"),
                instance.clone(),
            ]),
        ),
        (
            type_is(&[events::types::CURSOR_MOVED]),
            t_move,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_move),
                lit("px"),
                px.clone(),
                lit("py"),
                py.clone(),
                lit("modifiers"),
                modifiers.clone(),
                lit("mark_id"),
                mark_id.clone(),
                lit("mark_type"),
                mark_type.clone(),
                lit("mark_role"),
                mark_role.clone(),
                lit("instance"),
                instance.clone(),
            ]),
        ),
        (
            type_is(&[events::types::CURSOR_LEFT, events::types::MOUSE_CANCEL]),
            t_end,
            core::named_struct(vec![lit("type"), typed_type(t_end)]),
        ),
        (
            type_is(&[events::types::MOUSE_WHEEL]),
            t_wheel,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_wheel),
                lit("wheel_x"),
                wheel_x,
                lit("wheel_y"),
                wheel_y,
                lit("px"),
                px,
                lit("py"),
                py,
                lit("modifiers"),
                modifiers.clone(),
                lit("mark_id"),
                mark_id.clone(),
                lit("mark_type"),
                mark_type,
                lit("mark_role"),
                mark_role,
                lit("instance"),
                instance,
            ]),
        ),
        (
            type_is(&[events::types::KEY_PRESS, events::types::KEY_RELEASE]),
            t_key,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_key),
                lit("key"),
                key.clone(),
                lit("modifiers"),
                modifiers,
                lit("focused"),
                focused.clone(),
            ]),
        ),
        (
            type_is(&[events::types::FOCUS, events::types::BLUR]),
            t_focus,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_focus),
                lit("mark_id"),
                mark_id.clone(),
                lit("focused"),
                focused,
                lit("key"),
                key,
            ]),
        ),
        (
            type_is(&[
                events::types::ACTIVATE,
                events::types::INPUT,
                events::types::SUBMIT,
            ]),
            t_action,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_action),
                lit("mark_id"),
                mark_id.clone(),
            ]),
        ),
        (
            type_is(&[events::types::POPUP_OPEN, events::types::POPUP_CLOSE]),
            t_popup,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_popup),
                lit("mark_id"),
                mark_id.clone(),
                lit("session"),
                popup_session,
            ]),
        ),
        (
            type_is(&[events::types::VIEWPORT]),
            t_viewport,
            core::named_struct(vec![
                lit("type"),
                typed_type(t_viewport),
                lit("mark_id"),
                mark_id,
                lit("settled"),
                coalesce(vec![raw(events::SETTLED), lit(false)]),
            ]),
        ),
        (
            type_is(&[events::types::RELOAD]),
            t_reload,
            core::named_struct(vec![lit("type"), typed_type(t_reload)]),
        ),
    ];

    let mut iter = arms.into_iter();
    let (first_cond, first_tag, first_struct) = iter.next().expect("event arms non-empty");
    let mut case = when(
        first_cond,
        union::pack(first_struct, first_tag, &event_field),
    );
    for (cond, tag, val) in iter {
        case = case.when(cond, union::pack(val, tag, &event_field));
    }
    let expr = case.end().expect("event union CASE");
    cast_to_field(expr, &event_field)
}
pub(super) fn is_facet(name: &str) -> bool {
    avenger_chart::functions::composition(&name.to_ascii_lowercase())
        .is_some_and(|composition| composition.kind.takes_key())
}

/// The ids that the mark calls and the facet calls of `statements` write, each with the index of
/// its statement.
pub(super) fn written_ids(
    statements: &[ast::Stmt],
    library: &Library,
    active: &super::pipe_if::Active,
    allow_internal_widgets: bool,
) -> Vec<(String, usize, Part)> {
    let mut found = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        for call in (statement.syntax().descendants())
            .filter_map(ast::CallExpr::cast)
            .filter(|c| active.contains(c.syntax()))
            .filter(|c| !super::tooltip::in_tooltip_content_lambda(c.syntax()))
        {
            let names = call.path().and_then(|path| path.names());
            let part = match names.as_deref() {
                Some([name]) => match library.get(name).map(|function| function.family) {
                    Some(Family::Mark) => Some(Part::Mark),
                    Some(Family::Composition)
                        if matches!(
                            name.to_ascii_lowercase().as_str(),
                            "layout" | "layout_agg"
                        ) =>
                    {
                        Some(Part::Mark)
                    }
                    Some(Family::Composition) if is_facet(name) => Some(Part::Facet),
                    _ => None,
                },
                // Standard modules (such as `avenger.controls`) call primitive widgets through an
                // alias (`widgets.listbox`, `widgets.text_field`).
                Some([_, name])
                    if allow_internal_widgets
                        && matches!(
                            name.to_ascii_lowercase().as_str(),
                            "listbox" | "text_field"
                        ) =>
                {
                    Some(Part::Mark)
                }
                _ => None,
            };
            let id = named(call.arg_list().as_ref(), "id");
            let id = id.as_ref().and_then(literal_string);
            if let (Some(part), Some(id)) = (part, id) {
                found.push((id, index, part));
            }
        }
    }
    found
}

/// A name that a statement defines with no declared type, so the statement's value gives it one.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Untyped {
    /// A variable of a `DECLARE` without a type.
    Variable(String),
    /// A temporary table without a column list.
    Table(String),
}

impl Untyped {
    fn name(&self) -> &str {
        match self {
            Untyped::Variable(name) | Untyped::Table(name) => name,
        }
    }
}

/// What a statement defines without a type, and the names that it holds, in lower case.
#[derive(Clone, Debug, Default)]
pub(super) struct Shape {
    untyped: Vec<Untyped>,
    names: HashSet<String>,
}

/// The shape of each of `statements`.
pub(super) fn shapes(statements: &[ast::Stmt], active: &super::pipe_if::Active) -> Vec<Shape> {
    (statements.iter())
        .map(|statement| {
            let untyped = match statement {
                ast::Stmt::DeclareStmt(declare) if declare.ty().is_none() => (declare.names())
                    .filter_map(|name| name.text().map(Untyped::Variable))
                    .collect(),
                ast::Stmt::CreateViewStmt(create) => create
                    .name_path()
                    .and_then(|p| p.names())
                    .map(|names| Untyped::Table(names.join(".")))
                    .into_iter()
                    .collect(),
                ast::Stmt::CreateTableStmt(create) if create.column_list().is_none() => (create
                    .name_path())
                .and_then(|path| path.names())
                .map(|names| Untyped::Table(names.join(".")))
                .into_iter()
                .collect(),
                _ => Vec::new(),
            };
            let names = (statement.syntax().descendants())
                .filter(|node| active.contains(node))
                .filter_map(ast::NameRef::cast)
                .filter_map(|name| name.text())
                .map(|name| name.to_lowercase())
                .collect();
            Shape { untyped, names }
        })
        .collect()
}

/// The fields of `domain` of a mark whose fields of `inverted` are `positions`: an array of the
/// values of each position.
fn domain_fields(positions: &[(String, DataType)]) -> Vec<(String, DataType)> {
    (positions.iter())
        .map(|(channel, ty)| (channel.clone(), DataType::new_list(ty.clone(), true)))
        .collect()
}

/// The type of a field of `inverted` for a channel whose column has the type `column`: a
/// floating-point number for a numeric column, also behind a bin, a timestamp for a date, and
/// the type of the column for another. A channel that its mark does not write has `None`.
fn position_type(column: Option<DataType>) -> DataType {
    let Some(column) = column else {
        return DataType::Float64;
    };
    let values = match &column {
        ty if span::is_span(ty) => span::values_type(ty),
        ty if lump::is_lump(ty) => lump::values_type(ty),
        DataType::Dictionary(_, values) => values.as_ref().clone(),
        ty => ty.clone(),
    };
    match values {
        ty if ty.is_numeric() => DataType::Float64,
        DataType::Null => DataType::Float64,
        DataType::Date32 | DataType::Date64 => events::timestamp(),
        ty => ty,
    }
}

/// The names of the positional channels of the coordinate system `coord`, in the order of its
/// dimensions.
fn positions(coord: CoordKind) -> [&'static str; 2] {
    match coord {
        CoordKind::Cartesian | CoordKind::Canvas => ["x", "y"],
        CoordKind::Polar => ["theta", "radius"],
        CoordKind::Geo => ["longitude", "latitude"],
    }
}

/// The ids `held` of the parts `part` of a script, each once, as a list in a message.
fn listed(part: Part, held: impl Iterator<Item = String>) -> String {
    let noun = part.noun();
    let mut ids: Vec<String> = Vec::new();
    for id in held {
        let id = format!("`{id}`");
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    match ids.as_slice() {
        [] => format!("the script defines no {noun} with an `id`"),
        [only] => format!("the {noun} of the script with an `id` is {only}"),
        [rest @ .., last] => format!(
            "the {noun}s of the script with an `id` are {} and {last}",
            rest.join(", ")
        ),
    }
}

impl Pass<'_> {
    /// Records the mark call `function` at `range`, whose arguments are `list` and whose channels
    /// are `written`, when it has an `id`: the `id` that it writes, or `generated`. A call that
    /// lifts plans its arguments again, and the later plan replaces the record of the call.
    pub(super) fn event_mark(
        &mut self,
        function: &str,
        list: Option<&ast::ArgList>,
        generated: Option<&str>,
        written: &[Written],
        scope: Scope,
        range: TextRange,
    ) {
        let id = (named(list, "id").as_ref())
            .and_then(literal_string)
            .or_else(|| generated.map(String::from));
        let Some(id) = id else {
            return;
        };
        let id = self.instance_qualified(&id);
        let lifted = lifting::lifts(written).then(|| lifting::lifted_names(written));
        let keys: Vec<String> = match named(list, "keys") {
            Some(ast::Expr::ArrayExpr(array)) => (array.exprs())
                .filter_map(|key| literal_string(&key))
                .collect(),
            _ => Vec::new(),
        };
        // The type of a key's column, as the check of the keys reads it. A key that is no
        // column of the mark's rows has its error there, and no field.
        let keys = (keys.into_iter())
            .filter_map(|key| {
                let rows = scope.schema?;
                let data_type = match &lifted {
                    Some(columns) => {
                        let (value, _) = columns.iter().find(|(_, column)| *column == key)?;
                        self.type_of(value, scope)?
                    }
                    None => {
                        let field = rows.field_with_unqualified_name(&key).ok()?;
                        field.data_type().clone()
                    }
                };
                Some((key, data_type))
            })
            .collect();
        let keys = if function.eq_ignore_ascii_case("listbox") {
            vec![("token".into(), DataType::Utf8)]
        } else if function.eq_ignore_ascii_case("text_input")
            || function.eq_ignore_ascii_case("text_field")
        {
            vec![("text".into(), DataType::Utf8)]
        } else {
            keys
        };
        // A layout exposes its keys without offering plot coordinates.
        let is_raster = function.eq_ignore_ascii_case("mark_raster")
            || function.eq_ignore_ascii_case("mark_geo_raster");
        let is_geo_raster = function.eq_ignore_ascii_case("mark_geo_raster");
        let raster_transpose = is_raster
            && matches!(
                named(list, "transpose"),
                Some(ast::Expr::Literal(lit)) if lit.kind() == Some(ast::LiteralKind::True)
            );
        let positions = avenger_chart::functions::mark(function)
            .into_iter()
            .flat_map(|mark| positions(mark.coord).map(|channel| (mark.coord, channel)))
            .map(|(coord, channel)| {
                if coord == CoordKind::Canvas {
                    return (channel.to_string(), DataType::Float64);
                }
                let column = (written.iter())
                    .find(|value| value.channel == channel)
                    .and_then(|value| self.type_of(&value.value, scope))
                    .map(|ty| {
                        if is_raster {
                            if let DataType::List(elem) = ty {
                                return elem.data_type().clone();
                            }
                        }
                        ty
                    })
                    .or_else(|| {
                        if !is_raster {
                            return None;
                        }
                        let field_name = if is_geo_raster {
                            if (channel == "longitude") != raster_transpose {
                                "longitude_domain"
                            } else {
                                "latitude_domain"
                            }
                        } else if (channel == "x") != raster_transpose {
                            "x_domain"
                        } else {
                            "y_domain"
                        };
                        ["raster", "fill", "color", "opacity"]
                            .into_iter()
                            .find_map(|src| {
                                let v = written.iter().find(|v| v.channel == src)?;
                                let ty = self.type_of(&v.value, scope)?;
                                let matched = if is_geo_raster {
                                    avenger_chart::raster::is_geo_raster(&ty)
                                } else {
                                    avenger_chart::raster::is_raster_2d(&ty)
                                };
                                if !matched {
                                    return None;
                                }
                                let DataType::Struct(fields) = ty else {
                                    return None;
                                };
                                let (_, dom_field) = fields.find(field_name)?;
                                match dom_field.data_type() {
                                    DataType::List(elem) => Some(elem.data_type().clone()),
                                    _ => None,
                                }
                            })
                    });
                (channel.to_string(), position_type(column))
            })
            .collect();
        let mark = EventMark {
            id,
            statement: self.statement,
            call: range,
            keys,
            positions,
        };
        // The calls of the views of two instances of one component have one range.
        let known =
            (self.marks.iter_mut()).find(|known| known.call == range && known.id == mark.id);
        match known {
            Some(known) => *known = mark,
            None => self.marks.push(mark),
        }
    }

    /// Records the facet call at `range`, whose arguments are `list` and whose key is `key`,
    /// when it writes an `id`. A call that lifts plans its arguments again, and the later plan
    /// replaces the record of the call.
    pub(super) fn event_facet(
        &mut self,
        list: Option<&ast::ArgList>,
        key: Option<&Expr>,
        scope: Scope,
        range: TextRange,
    ) {
        let id = named(list, "id").as_ref().and_then(literal_string);
        let (Some(id), Some(key)) = (id, key) else {
            return;
        };
        let Some(data_type) = self.type_of(key, scope) else {
            return;
        };
        let facet = EventFacet {
            id,
            statement: self.statement,
            call: range,
            key: (crate::functions::declaration::column_name(key), data_type),
        };
        match self.facets.iter_mut().find(|known| known.call == range) {
            Some(known) => *known = facet,
            None => self.facets.push(facet),
        }
    }

    /// The struct columns of a read of the events under the scan name `qualifier`, each with the
    /// expression of its struct over the columns of the log: for each mark that the statement
    /// names in the column, a field of the mark. A column in which the statement names no mark
    /// is not a column of the read.
    pub(super) fn struct_columns(
        &mut self,
        qualifier: &TableReference,
    ) -> Vec<(StructColumn, Expr)> {
        if self.statement_mentions_viewport
            && !self.named.iter().any(|n| n.column == StructColumn::Size)
        {
            self.viewport_subscription
                .merge(events::ViewportSubscription::All);
        }
        let mut columns = Vec::new();
        for column in StructColumn::ALL {
            let names: Vec<Named> = (self.named.iter())
                .filter(|named| named.column == column)
                .cloned()
                .collect();
            let mut fields: Vec<(String, Expr)> = Vec::new();
            for name in names {
                if fields
                    .iter()
                    .any(|(id, _)| id.eq_ignore_ascii_case(&name.id))
                {
                    continue;
                }
                let field = match column.part() {
                    Part::Mark => self.mark_field(column, &name, qualifier),
                    Part::Facet => self.facet_field(&name, qualifier),
                };
                if let Some(field) = field {
                    fields.push(field);
                }
            }
            if fields.is_empty() {
                continue;
            }
            let args = (fields.into_iter())
                .flat_map(|(id, value)| [lit(id), value])
                .collect();
            columns.push((column, core::named_struct(args)));
        }
        columns
    }

    /// The field of the mark that `name` names in `column`, with the `id` of the mark, or `None`
    /// with the reason in `missing`, which is an error where the path of `name` then reads no
    /// field.
    fn mark_field(
        &mut self,
        column: StructColumn,
        name: &Named,
        qualifier: &TableReference,
    ) -> Option<(String, Expr)> {
        // Quoting a relative path gives a parent access to its own parts.
        // A script cannot use the qualified path to bypass the component boundary.
        if self.instance.is_none() {
            if let Some((root, _)) = name.id.split_once('.') {
                if self
                    .instances
                    .iter()
                    .any(|i| i.parent.is_none() && i.id.eq_ignore_ascii_case(root))
                {
                    self.error_once(name.at, format!("The script cannot read the private mark `{}`. Read it in the component body and expose the result through a target", name.id));
                    return None;
                }
            }
        }
        // The records of the statements above the read are of this round, and those of the
        // statements below it are of the round before, each of a statement without an error. A
        // statement holds no record of its own marks.
        let statement = self.statement;
        let above = self.recorded.marks.iter();
        let below = (self.known.marks.iter()).filter(|mark| mark.statement > statement);
        // A body names the marks of its instance's view by their own ids.
        let wanted = self.instance_qualified(&name.id);
        let marks: Vec<EventMark> = (above.chain(below))
            .filter(|mark| mark.id.eq_ignore_ascii_case(&wanted))
            .cloned()
            .collect();
        self.used_known |= marks.iter().any(|mark| mark.statement > statement);
        let Some(first) = marks.first() else {
            self.unheld(name);
            return None;
        };
        if let Some(other) = marks.iter().find(|mark| mark.id != first.id) {
            self.error_once(
                name.at,
                format!(
                    "The ids `{}` and `{}` of two marks differ only in case, and the name of a \
                     field ignores case: give one of the marks another `id`",
                    first.id, other.id
                ),
            );
        }
        let differ = marks
            .iter()
            .any(|mark| mark.keys != first.keys || mark.positions != first.positions);
        if differ {
            self.error_once(
                name.at,
                format!(
                    "Two marks have the id `{}`, and their keys or their coordinate systems \
                     differ, so the field has no one type: give one of the marks another `id`",
                    first.id
                ),
            );
        }
        let log = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
        // The cast of the text at `place` of the list `list` of the log. A text that the type
        // does not read gives NULL, as the text of a row of another mark can be.
        let cast = |list: &str, place: Expr, ty: &DataType| {
            let text = array_element(log(list), place);
            match can_cast_types(&DataType::Utf8, ty) {
                true => try_cast(text, ty.clone()),
                false => text,
            }
        };
        if column != StructColumn::Size
            && first.positions.is_empty()
            && (column != StructColumn::Keys || first.keys.is_empty())
        {
            let message = if column == StructColumn::Keys {
                format!(
                    "Layout `{}` needs interactive => TRUE and keys => ['id'] to expose a key",
                    first.id
                )
            } else {
                format!("Layout `{}` has no positions or domains", first.id)
            };
            self.missing.push((name.clone(), message));
            return None;
        }
        let id = lit(first.id.clone());
        let (set, fields) = match column {
            StructColumn::Keys => {
                if first.keys.is_empty() {
                    let message = format!(
                        "The mark `{}` has no keys, so `keys` has no field of it: give the mark \
                         its keys, as `keys => ['id']`",
                        first.id
                    );
                    self.missing.push((name.clone(), message));
                    return None;
                }
                let fields: Vec<Expr> = (first.keys.iter().enumerate())
                    .flat_map(|(index, (key, ty))| {
                        [
                            lit(key.clone()),
                            cast(events::KEY_TEXTS, lit(index as i64 + 1), ty),
                        ]
                    })
                    .collect();
                (log(events::MARK_ID).eq(id), fields)
            }
            StructColumn::Facet => return None,
            StructColumn::Inverted => {
                // The place of the mark among the layers of the plot under the pointer, whose
                // positions are two texts for each layer.
                let layer = datafusion::logical_expr::cast(
                    array_position(log(events::PLOT_MARKS), id, lit(1_i64)),
                    DataType::Int64,
                );
                let fields: Vec<Expr> = (first.positions.iter().enumerate())
                    .flat_map(|(index, (channel, ty))| {
                        let place = layer.clone() * lit(2_i64) - lit(1_i64 - index as i64);
                        [
                            lit(channel.clone()),
                            cast(events::INVERTED_TEXTS, place, ty),
                        ]
                    })
                    .collect();
                (layer.clone().is_not_null(), fields)
            }
            StructColumn::Domain => {
                // The place of the mark among the layers whose domains the row holds, which are
                // two lists for each layer.
                let layer = datafusion::logical_expr::cast(
                    array_position(log(events::DOMAIN_MARKS), id, lit(1_i64)),
                    DataType::Int64,
                );
                let fields: Vec<Expr> = (domain_fields(&first.positions).iter().enumerate())
                    .flat_map(|(index, (channel, ty))| {
                        let place = layer.clone() * lit(2_i64) - lit(1_i64 - index as i64);
                        let values = array_element(log(events::DOMAIN_TEXTS), place);
                        [lit(channel.clone()), try_cast(values, ty.clone())]
                    })
                    .collect();
                (layer.clone().is_not_null(), fields)
            }
            StructColumn::Size => {
                self.viewport_subscription
                    .merge(events::ViewportSubscription::Ids([first.id.clone()].into()));
                let layer = datafusion::logical_expr::cast(
                    array_position(log(events::SIZE_MARKS), id, lit(1_i64)),
                    DataType::Int64,
                );
                let width = array_element(log(events::SIZE_WIDTHS), layer.clone());
                let height = array_element(log(events::SIZE_HEIGHTS), layer.clone());
                let plot_w = array_element(log(events::PLOT_WIDTHS), layer.clone());
                let plot_h = array_element(log(events::PLOT_HEIGHTS), layer.clone());
                let plot_area = when(
                    plot_w
                        .clone()
                        .is_not_null()
                        .and(plot_h.clone().is_not_null()),
                    core::named_struct(vec![lit("width"), plot_w, lit("height"), plot_h]),
                )
                .end()
                .ok()?;
                let fields = vec![
                    lit("width"),
                    width,
                    lit("height"),
                    height,
                    lit("pixel_ratio"),
                    log(events::PIXEL_RATIO),
                    lit("plot_area"),
                    plot_area,
                ];
                (layer.clone().is_not_null(), fields)
            }
        };
        // Key domains come from the focused plots. Their owner was already
        // checked by the keyboard row filter. Inversion always uses the pointer.
        let mut local = self.local_event(qualifier, events::PANEL, set.clone());
        if matches!(column, StructColumn::Domain) {
            let key = log(events::TYPE).in_list(
                vec![
                    lit(events::types::KEY_PRESS),
                    lit(events::types::KEY_RELEASE),
                ],
                false,
            );
            local = local.or(key.and(self.local_event(qualifier, events::FOCUS_PANEL, set)));
        }
        let field = when(local, core::named_struct(fields)).end().ok()?;
        let local = first.id[first.id.len() - name.id.len()..].to_string();
        Some((local, field))
    }

    /// The id and the component of the instance whose view holds the mark `id` of `part`, when
    /// the pass plans the script, outside every instance.
    fn instance_of_mark(&self, part: Part, id: &str) -> Option<(String, String)> {
        if part != Part::Mark || self.instance.is_some() {
            return None;
        }
        (self.instances.iter())
            .filter(|instance| instance.parent.is_none())
            .find(|instance| {
                let qualified = format!("{}.{id}", instance.id);
                (self.written_ids.iter()).any(|(written, _, kind)| {
                    *kind == Part::Mark && written.eq_ignore_ascii_case(&qualified)
                })
            })
            .map(|instance| (instance.id.clone(), instance.component.clone()))
    }

    /// The field of the facet that `name` names in `facet`, with the `id` of the facet, or
    /// `None` with the reason in `missing`.
    fn facet_field(&mut self, name: &Named, qualifier: &TableReference) -> Option<(String, Expr)> {
        let statement = self.statement;
        let above = self.recorded.facets.iter();
        let below = (self.known.facets.iter()).filter(|facet| facet.statement > statement);
        let facets: Vec<EventFacet> = (above.chain(below))
            .filter(|facet| facet.id.eq_ignore_ascii_case(&name.id))
            .cloned()
            .collect();
        self.used_known |= facets.iter().any(|facet| facet.statement > statement);
        let Some(first) = facets.first() else {
            self.unheld(name);
            return None;
        };
        if let Some(other) = facets.iter().find(|facet| facet.id != first.id) {
            self.error_once(
                name.at,
                format!(
                    "The ids `{}` and `{}` of two facets differ only in case, and the name of a \
                     field ignores case: give one of the facets another `id`",
                    first.id, other.id
                ),
            );
        }
        if facets.iter().any(|facet| facet.key != first.key) {
            self.error_once(
                name.at,
                format!(
                    "Two facets have the id `{}`, and their keys differ in name or in type, so \
                     the field has no one type: give one of the facets another `id`",
                    first.id
                ),
            );
        }
        let log = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
        // The place of the facet among the facets around the plot under the pointer, whose
        // keys are one text for each.
        let place = datafusion::logical_expr::cast(
            array_position(log(events::PLOT_FACETS), lit(first.id.clone()), lit(1_i64)),
            DataType::Int64,
        );
        let (key, ty) = &first.key;
        let text = array_element(log(events::FACET_TEXTS), place.clone());
        let value = match can_cast_types(&DataType::Utf8, ty) {
            true => try_cast(text, ty.clone()),
            false => text,
        };
        let fields = vec![lit(key.clone()), value];
        let field = when(place.is_not_null(), core::named_struct(fields))
            .end()
            .ok()?;
        Some((first.id.clone(), field))
    }

    /// The path of `name` names a part of which the pass holds no record. In a round that is not
    /// strict, the statement waits where a statement of the script writes the `id`: a statement
    /// below this one, or one above it that waits in this round. Otherwise the reason is in
    /// `missing`, which is an error where the path then reads no field.
    fn unheld(&mut self, name: &Named) {
        let statement = self.statement;
        let part = name.column.part();
        let wanted = self.instance_qualified(&name.id);
        let written: Vec<(String, usize)> = (self.written_ids.iter())
            .filter(|(id, _, kind)| *kind == part && id.eq_ignore_ascii_case(&wanted))
            .map(|(id, at, _)| (id.clone(), *at))
            .collect();
        // The statement waits for the record, which a next round holds.
        if !written.is_empty() && !self.strict {
            self.waited = true;
            return;
        }
        let below = written.iter().find(|(_, at)| *at >= statement);
        let instance = self.instance_of_mark(part, &name.id);
        let message = match (below, written.first(), instance) {
            (Some((id, at)), _, _) => self.cycle(part, id, *at),
            (None, Some((id, _)), _) => {
                let noun = part.noun();
                format!(
                    "The {noun} `{id}` is of a statement above this read that has an error, so \
                     the read has no field of the {noun}"
                )
            }
            // A mark of the view of an instance, which the script names by its own id.
            (None, None, Some((id, component))) => {
                format!(
                    "The mark `{}` is of the view of the instance `{id}` of the component \
                     {component}, and the script reads no field of a mark of an instance: read it \
                     in the body of {component}, and give the script what it needs through a \
                     target",
                    name.id
                )
            }
            (None, None, None) => {
                let held: Vec<String> = match part {
                    Part::Mark => (self.recorded.marks.iter())
                        .chain((self.known.marks.iter()).filter(|mark| mark.statement > statement))
                        .map(|mark| mark.id.clone())
                        .collect(),
                    Part::Facet => (self.recorded.facets.iter())
                        .chain(
                            (self.known.facets.iter()).filter(|facet| facet.statement > statement),
                        )
                        .map(|facet| facet.id.clone())
                        .collect(),
                };
                // A mark has its fields in the other columns.
                let mark = (self.written_ids.iter()).any(|(id, _, kind)| {
                    part == Part::Facet && *kind == Part::Mark && id.eq_ignore_ascii_case(&name.id)
                });
                let note = match mark {
                    true => format!(
                        ". `{}` is the `id` of a mark, whose fields are in `keys`, `inverted`, `domain`, and `size`",
                        name.id
                    ),
                    false => String::new(),
                };
                format!(
                    "No {} has the id `{}`, which this path names in `{}`: {}{note}",
                    part.noun(),
                    name.id,
                    name.column.name(),
                    listed(part, held.into_iter())
                )
            }
        };
        self.missing.push((name.clone(), message));
    }

    /// The reason that the statement that the pass plans holds no record of the mark or the
    /// facet `id` of the statement `at`, which is not above it, after the rounds: the statement
    /// of the part waits for a name whose type this statement gives, so the two wait for each
    /// other. The reason names the declaration that ends the wait.
    fn cycle(&self, part: Part, id: &str, at: usize) -> String {
        let noun = part.noun();
        if at == self.statement {
            return format!(
                "The statement of the {noun} `{id}` reads the events of the {noun}, and a \
                 statement can't wait for its own {noun}s: read the events in a statement above \
                 it, in the `SET` of a variable whose `DECLARE` has a type or in a temporary \
                 table that declares its columns"
            );
        }
        match self.waited_for(at) {
            Some(Untyped::Variable(name)) => format!(
                "The statement of the {noun} `{id}` reads the variable `{name}`, and `{name}` \
                 takes its type from this read of the events of the {noun}: declare `{name}` \
                 with a type, and read the events in a `SET`, as `DECLARE {name} STRING; SET \
                 {name} = ...`"
            ),
            Some(Untyped::Table(name)) => format!(
                "The statement of the {noun} `{id}` reads the table `{name}`, and the columns \
                 of `{name}` take their types from this read of the events of the {noun}: \
                 declare the columns of `{name}`, as `CREATE TABLE {name} (column TYPE, \
                 ...) AS ...`"
            ),
            None => format!(
                "The {noun} `{id}` is of a statement below this read that has an error, so the \
                 read has no field of the {noun}"
            ),
        }
    }

    /// The name without a type that the statement `mark` reads and that takes its type from the
    /// statement that the pass plans, directly or through other names without a type.
    fn waited_for(&self, mark: usize) -> Option<Untyped> {
        let reads = |reader: usize| -> Vec<(usize, Untyped)> {
            let Some(shape) = self.shapes.get(reader) else {
                return Vec::new();
            };
            (self.shapes.iter().enumerate())
                .take(reader)
                .flat_map(|(index, shape)| shape.untyped.iter().map(move |name| (index, name)))
                .filter(|(_, name)| shape.names.contains(&name.name().to_lowercase()))
                .map(|(index, name)| (index, name.clone()))
                .collect()
        };
        (reads(mark).into_iter()).find_map(|(first, name)| {
            let mut seen = HashSet::new();
            let mut next = vec![first];
            while let Some(index) = next.pop() {
                if index == self.statement {
                    return Some(name);
                }
                if seen.insert(index) {
                    next.extend(reads(index).into_iter().map(|(index, _)| index));
                }
            }
            None
        })
    }

    /// Reports `message` at `range`, once for the two.
    fn error_once(&mut self, range: TextRange, message: String) {
        let known =
            (self.diagnostics.iter()).any(|known| known.range == range && known.message == message);
        if !known {
            self.error(range, message);
        }
    }

    /// After the pass over a statement whose errors start at `from`: where a path names in a
    /// struct column a part that gave no field, the error of the path is the reason, at the
    /// name. A path that reads a column of another table has no error, and keeps none.
    pub(super) fn event_field_errors(&mut self, from: usize) {
        for (name, message) in std::mem::take(&mut self.missing) {
            let at = |known: &Diagnostic| known.range == name.column_at || known.range == name.at;
            let Some(first) = (self.diagnostics.iter().skip(from)).position(at) else {
                continue;
            };
            let mut place = 0;
            self.diagnostics.retain(|known| {
                place += 1;
                place <= from || !at(known)
            });
            self.diagnostics
                .insert(from + first, Diagnostic::new(name.at, message));
        }
    }

    /// The help of a name `name` that a scope lacks, when it is a struct column of the events
    /// and the script reads the events: the column holds the marks that its statement names.
    pub(super) fn struct_column_help(&self, name: &str) -> Option<String> {
        let column = StructColumn::of(name)?;
        if self.event_reads.is_empty()
            && self.new_event_reads.is_empty()
            && self.statement_new_events.is_empty()
        {
            return None;
        }
        let (noun, id) = match column.part() {
            Part::Mark => ("mark", "bars"),
            Part::Facet => ("facet", "panels"),
        };
        Some(format!(
            ": a read of avenger.events has the column `{0}` in a statement that names a {noun} \
             in it, as `{0}.{id}`, so the statement that reads avenger.events names the {noun}",
            column.name()
        ))
    }
}
