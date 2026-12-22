//! The reads of the built-in table of events, [`super::EVENTS`]: the marks, the facets, and the
//! variables whose fields a read holds in its struct columns, the fields as casts of the text of
//! the log.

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
use crate::library::{Family, Library};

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
    /// The key of the panel under the pointer, by the `id` of its facet.
    Facet,
    /// The value that a row gives a variable, by the name of the variable.
    Value,
}

/// A part of a script whose name is a field of a struct column: a mark or a facet of its charts,
/// by its `id`, or a variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Mark,
    Facet,
    Variable,
}

impl Part {
    fn noun(self) -> &'static str {
        match self {
            Part::Mark => "mark",
            Part::Facet => "facet",
            Part::Variable => "variable",
        }
    }
}

impl StructColumn {
    const ALL: [Self; 5] = [
        Self::Keys,
        Self::Inverted,
        Self::Domain,
        Self::Facet,
        Self::Value,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Keys => events::KEYS,
            Self::Inverted => events::INVERTED,
            Self::Domain => events::DOMAIN,
            Self::Facet => events::FACET,
            Self::Value => events::VALUE,
        }
    }

    /// The part whose name is a field of the column.
    fn part(self) -> Part {
        match self {
            Self::Keys | Self::Inverted | Self::Domain => Part::Mark,
            Self::Facet => Part::Facet,
            Self::Value => Part::Variable,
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

impl EventMark {
    /// The type of the field of the mark in the struct column `column` of a read of the events,
    /// `keys`, `inverted`, or `domain`, without regard to case: the struct of its keys, of its
    /// position, or of the domains of its positions. `None` for another name, and for the keys
    /// of a mark without keys.
    pub fn field_type(&self, column: &str) -> Option<DataType> {
        let fields = match StructColumn::of(column)? {
            StructColumn::Keys => self.keys.clone(),
            StructColumn::Inverted => self.positions.clone(),
            StructColumn::Domain => domain_fields(&self.positions),
            StructColumn::Facet | StructColumn::Value => return None,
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

/// Whether `name` is the name of a facet function, a composition that takes a key.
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
) -> Vec<(String, usize, Part)> {
    let mut found = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        for call in (statement.syntax().descendants())
            .filter_map(ast::CallExpr::cast)
            .filter(|c| active.contains(c.syntax()))
        {
            let names = call.path().and_then(|path| path.names());
            let part = match names.as_deref() {
                Some([.., name])
                    if name.eq_ignore_ascii_case("text_input")
                        && named(call.arg_list().as_ref(), "value").is_some() =>
                {
                    Some(Part::Mark)
                }
                Some([name]) => match library.get(name).map(|function| function.family) {
                    Some(Family::Mark) => Some(Part::Mark),
                    Some(Family::Composition)
                        if matches!(
                            name.to_ascii_lowercase().as_str(),
                            "layout" | "layout_agg" | "listbox" | "text_field"
                        ) =>
                    {
                        Some(Part::Mark)
                    }
                    Some(Family::Composition) if is_facet(name) => Some(Part::Facet),
                    _ => None,
                },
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

/// The names of the variables of the `SET`s of `statements` whose `OPTIONS` ask for the rows of
/// their new values, with `events = TRUE`, as the statements write the names.
pub(super) fn row_variables(statements: &[ast::Stmt]) -> Vec<String> {
    let mut found = Vec::new();
    for statement in statements {
        let ast::Stmt::SetStmt(set) = statement else {
            continue;
        };
        let asks = set.options().is_some_and(|options| {
            (options.syntax().children())
                .filter_map(ast::OptionEntry::cast)
                .any(|entry| {
                    let events = (entry.name().and_then(|name| name.text()))
                        .is_some_and(|name| name.eq_ignore_ascii_case("events"));
                    let asked = matches!(
                        entry.expr(),
                        Some(ast::Expr::Literal(literal))
                            if literal.kind() == Some(ast::LiteralKind::True)
                    );
                    events && asked
                })
        });
        if !asks {
            continue;
        }
        let targets: Vec<ast::NameRef> = match (set.name_ref(), set.name_list()) {
            (Some(name), _) => vec![name],
            (None, Some(list)) => list.name_refs().collect(),
            (None, None) => Vec::new(),
        };
        found.extend(targets.iter().filter_map(|target| target.text()));
    }
    found
}

/// Whether a row of the events holds a value of the type `ty`: the log holds the value as text,
/// which a read casts back, so the type is one whose text gives the value again.
pub(super) fn row_type(ty: &DataType) -> bool {
    let text = ty.is_numeric()
        || matches!(
            ty,
            DataType::Boolean
                | DataType::Utf8
                | DataType::LargeUtf8
                | DataType::Utf8View
                | DataType::Date32
                | DataType::Timestamp(..)
        );
    text && can_cast_types(ty, &DataType::Utf8) && can_cast_types(&DataType::Utf8, ty)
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
        let positions = avenger_chart::functions::mark(function)
            .into_iter()
            .flat_map(|mark| positions(mark.coord).map(|channel| (mark.coord, channel)))
            .map(|(coord, channel)| {
                if coord == CoordKind::Canvas {
                    return (channel.to_string(), DataType::Float64);
                }
                let column = (written.iter())
                    .find(|value| value.channel == channel)
                    .and_then(|value| self.type_of(&value.value, scope));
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
                    Part::Variable => self.variable_field(&name, qualifier),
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
        if first.positions.is_empty() && (column != StructColumn::Keys || first.keys.is_empty()) {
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
            StructColumn::Facet | StructColumn::Value => return None,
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

    /// The variables of the script whose `SET`s ask for the rows of their new values, each
    /// once, with its name as its `DECLARE` writes it and its type.
    pub(super) fn row_variables(&self) -> Vec<(String, DataType)> {
        let mut found: Vec<(String, DataType)> = Vec::new();
        for name in &self.row_variables {
            let declared =
                (self.variables.iter()).find(|variable| variable.name.eq_ignore_ascii_case(name));
            if let Some(variable) = declared {
                if !found.iter().any(|(known, _)| *known == variable.name) {
                    found.push((variable.name.clone(), variable.ty.data_type().clone()));
                }
            }
        }
        found
    }

    /// The field of the variable that `name` names in `value`, with the name of the variable as
    /// its `DECLARE` writes it, or `None` with the reason in `missing`. The field holds the
    /// value of a row that sets the variable, which only the variable of a `SET` that asks for
    /// its rows has. The `SET` stands above the read or below it, since the type of the field
    /// is the type of the variable's `DECLARE`.
    fn variable_field(
        &mut self,
        name: &Named,
        qualifier: &TableReference,
    ) -> Option<(String, Expr)> {
        // A body names its variables and its targets by their own names.
        let wanted = self.instance_bound(&name.id);
        let declared = (self.variables.iter())
            .find(|variable| variable.name.eq_ignore_ascii_case(&wanted))
            .map(|variable| (variable.name.clone(), variable.ty.data_type().clone()));
        let Some((variable, ty)) = declared else {
            // The variable of a statement that waits has no type in this round.
            let waits = &self.waiting_variables;
            if waits
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&name.id))
            {
                self.waited = true;
                return None;
            }
            let rows: Vec<String> = (self.row_variables.iter())
                .map(|variable| format!("`{variable}`"))
                .collect();
            let held = match rows.as_slice() {
                [] => "no variable of the script makes rows".to_string(),
                [only] => format!("the variable of the script that makes rows is {only}"),
                [rest @ .., last] => format!(
                    "the variables of the script that make rows are {} and {last}",
                    rest.join(", ")
                ),
            };
            let message = format!(
                "No variable has the name `{}`, which this path names in `value`: {held}",
                name.id
            );
            self.missing.push((name.clone(), message));
            return None;
        };
        let asks = (self.row_variables.iter()).any(|known| known.eq_ignore_ascii_case(&variable));
        if !asks || !row_type(&ty) {
            let message = match asks {
                false => format!(
                    "The variable `{variable}` makes no row of the events, so `value` has no \
                     field of it: a row is of the variable of a SET with a schedule that asks \
                     for its rows, as `SET {variable} = ... OPTIONS (every = 1000, events = TRUE)`"
                ),
                true => format!(
                    "A row of the events holds no value of the type {}, the type of \
                     `{variable}`, so `value` has no field of it",
                    crate::types::googlesql_name(&ty)
                ),
            };
            self.missing.push((name.clone(), message));
            return None;
        }
        let log = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
        // A row of another variable holds the text of another type, and a variable can take
        // NULL, so the name of the row's variable tells the row.
        let set = log(events::VARIABLE).eq(self.event_variable(variable.clone()));
        let field = when(set, try_cast(log(events::VALUE_TEXT), ty))
            .end()
            .ok()?;
        // The field of a body's variable has the body's name of it.
        let field_name = match self.instance {
            Some(_) => name.id.clone(),
            None => variable,
        };
        Some((field_name, field))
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
                    // A variable has its `DECLARE` above every read.
                    Part::Variable => Vec::new(),
                };
                // A mark has its fields in the other columns.
                let mark = (self.written_ids.iter()).any(|(id, _, kind)| {
                    part == Part::Facet && *kind == Part::Mark && id.eq_ignore_ascii_case(&name.id)
                });
                let note = match mark {
                    true => format!(
                        ". `{}` is the `id` of a mark, whose fields are in `keys`, `inverted`, and `domain`",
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
            Part::Variable => ("variable", "beat"),
        };
        Some(format!(
            ": a read of avenger.events has the column `{0}` in a statement that names a {noun} \
             in it, as `{0}.{id}`, so the statement that reads avenger.events names the {noun}",
            column.name()
        ))
    }
}
