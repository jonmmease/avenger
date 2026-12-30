//! The raster aggregate: an inner aggregate over the cells of a dense pixel grid.
//!
//! Each row's pixels give its cell, and the cell is the row's group in the inner aggregate's
//! groups accumulator, so no hash table groups the rows. The inner accumulator holds a dense
//! grid of its own state for each group of the query, and its states, as DataFusion defines
//! them, carry the partial grids from each partition to the final merge.
//!
//! Grid dimensions (`width`, and `height` when rows bin by y) are passed as runtime `Int64`
//! arguments that must not reference input columns, so a planned query can bind or recompute
//! them via `with_param_values`.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use arrow::array::{
    new_empty_array, Array, ArrayRef, AsArray, BooleanArray, ListArray, RecordBatch,
    RecordBatchOptions,
};
use arrow::buffer::{BooleanBuffer, NullBuffer, OffsetBuffer};
use arrow::compute::{cast, SortOptions};
use arrow::datatypes::{DataType, Field, FieldRef, Float32Type, Int64Type, Schema};
use datafusion::common::{
    exec_err, internal_err, not_impl_err, plan_err, DataFusionError, Result, ScalarValue,
};
use datafusion::logical_expr::function::{AccumulatorArgs, StateFieldsArgs};
use datafusion::logical_expr::type_coercion::functions::fields_with_udf;
use datafusion::logical_expr::utils::format_state_name;
use datafusion::logical_expr::{
    Accumulator, AggregateUDF, AggregateUDFImpl, EmitTo, GroupsAccumulator, Signature, Volatility,
};
use datafusion::physical_expr::utils::collect_columns;
use datafusion::physical_expr::{GroupsAccumulatorAdapter, PhysicalExpr, PhysicalSortExpr};

/// Default upper bound on the number of cells (`width * height`) in a single raster grid
/// (4096 × 4096 = 16,777,216 cells).
pub const DEFAULT_MAX_CELLS: usize = 16_777_216;

/// A grid of positive pixel cells, and whether rows bin by y as well as x.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Grid {
    width: usize,
    height: usize,
    binned_y: bool,
}

impl Grid {
    fn cells(&self) -> usize {
        self.width * self.height
    }

    /// The pixel and dimension arguments before the inner aggregate's arguments.
    fn header(&self) -> usize {
        2 * (1 + usize::from(self.binned_y))
    }
}

/// The resolved specification of a raster accumulator's grid dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GridSpec {
    /// `width` or `height` is `NULL`: emit a `NULL` list for each group.
    Null,
    /// `width == 0` or `height == 0`: emit an empty list `[]` for each group.
    Empty,
    /// Positive grid with `1 <= width * height <= max_cells`.
    Sized(Grid),
}

/// Evaluate a column-free dimension expression against a 1-row empty-schema batch.
fn eval_dim(expr: &Arc<dyn PhysicalExpr>, name: &str) -> Result<Option<i64>> {
    if !collect_columns(expr).is_empty() {
        return exec_err!("raster {name} must not depend on input columns");
    }
    let batch = RecordBatch::try_new_with_options(
        Arc::new(Schema::empty()),
        vec![],
        &RecordBatchOptions::new().with_row_count(Some(1)),
    )?;
    let value = expr.evaluate(&batch)?;
    let array = cast(&value.into_array(1)?, &DataType::Int64)?;
    let ints = array.as_primitive::<Int64Type>();
    Ok(ints.is_valid(0).then(|| ints.value(0)))
}

/// Validate and resolve integer dimensions into a [`GridSpec`].
fn resolve_dimensions(
    width: Option<i64>,
    height: Option<i64>,
    binned_y: bool,
    max_cells: usize,
) -> Result<GridSpec> {
    let (Some(w), Some(h)) = (width, if binned_y { height } else { Some(1) }) else {
        return Ok(GridSpec::Null);
    };
    if w < 0 {
        return exec_err!("raster width must be non-negative, got {w}");
    }
    if binned_y && h < 0 {
        return exec_err!("raster height must be non-negative, got {h}");
    }
    if w == 0 || h == 0 {
        return Ok(GridSpec::Empty);
    }
    let (w, h) = (w as usize, h as usize);
    let cells = w
        .checked_mul(h)
        .filter(|&cells| cells <= max_cells)
        .ok_or_else(|| {
            DataFusionError::Execution(format!(
                "raster grid {w} × {h} exceeds maximum of {max_cells} cells"
            ))
        })?;
    debug_assert!(cells > 0);
    Ok(GridSpec::Sized(Grid {
        width: w,
        height: h,
        binned_y,
    }))
}

/// The synthetic state fields for an aggregate's ordering arguments.
fn ordering_fields(name: &str, fields: &[FieldRef]) -> Vec<FieldRef> {
    fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let name = format_state_name(name, &format!("order_{index}"));
            Arc::new(Field::new(name, field.data_type().clone(), true))
        })
        .collect()
}

/// Build empty (or all-NULL) `ListArray`s of `groups` rows, one for each element data type.
fn empty_lists(types: &[DataType], groups: usize, null: bool) -> Result<Vec<ArrayRef>> {
    let offsets = OffsetBuffer::from_lengths(std::iter::repeat_n(0, groups));
    let nulls = null.then(|| NullBuffer::new_null(groups));
    types
        .iter()
        .map(|data_type| {
            let field = Arc::new(Field::new_list_field(data_type.clone(), true));
            let values = new_empty_array(data_type);
            Ok(Arc::new(ListArray::try_new(
                field,
                offsets.clone(),
                values,
                nulls.clone(),
            )?) as ArrayRef)
        })
        .collect()
}

/// An inner aggregate over the cells of a grid.
///
/// Argument layout:
/// - 1D (`binned_y == false`): `[x_px, width, ...inner_args, ...order_by_args]`
/// - 2D (`binned_y == true`): `[x_px, y_px, width, height, ...inner_args, ...order_by_args]`
///
/// Its result is a list of the inner aggregate's values, one for each cell, row by row from the
/// top.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct RasterizeUdaf {
    inner: Arc<AggregateUDF>,
    binned_y: bool,
    max_cells: usize,
    /// The sort options of the ordering values, which follow the inner aggregate's arguments.
    ordering: Vec<SortOptions>,
    ignore_nulls: bool,
    name: String,
    signature: Signature,
}

impl RasterizeUdaf {
    pub(crate) fn new(
        inner: Arc<AggregateUDF>,
        binned_y: bool,
        max_cells: usize,
        ordering: Vec<SortOptions>,
        ignore_nulls: bool,
    ) -> Self {
        let mut name = format!("rasterize_{}", inner.name());
        if !ordering.is_empty() {
            name.push('_');
            for sort in &ordering {
                name.push(if sort.descending { 'd' } else { 'a' });
                name.push(if sort.nulls_first { 'f' } else { 'l' });
            }
        }
        if ignore_nulls {
            name.push_str("_ignore_nulls");
        }
        if max_cells != DEFAULT_MAX_CELLS {
            name.push_str(&format!("_max{max_cells}"));
        }
        Self {
            name,
            inner,
            binned_y,
            max_cells,
            ordering,
            ignore_nulls,
            signature: Signature::user_defined(Volatility::Immutable),
        }
    }

    /// The pixel arguments before the dimensions: `x`, and `y` when rows bin by it.
    fn pixels(&self) -> usize {
        1 + usize::from(self.binned_y)
    }

    /// The pixel and dimension arguments before the inner aggregate's arguments.
    fn header(&self) -> usize {
        2 * self.pixels()
    }

    /// Where the inner aggregate's arguments end and the ordering values start.
    fn values_end(&self, args: usize) -> usize {
        args - self.ordering.len()
    }

    /// The inner aggregate's groups accumulator, over the outer call's arguments after the
    /// header. The inner aggregate keeps its own argument expressions, so it can read a literal
    /// argument, such as a percentile.
    fn inner_accumulator(&self, args: &AccumulatorArgs) -> Result<Box<dyn GroupsAccumulator>> {
        let (header, values_end) = (self.header(), self.values_end(args.exprs.len()));
        let order_bys = args.exprs[values_end..]
            .iter()
            .zip(&self.ordering)
            .map(|(expr, options)| PhysicalSortExpr::new(expr.clone(), *options))
            .collect();
        let inner = Arc::new(InnerArgs {
            udaf: self.inner.clone(),
            return_field: self
                .inner
                .return_field(&args.expr_fields[header..values_end])?,
            schema: args.schema.clone(),
            exprs: args.exprs[header..values_end].to_vec(),
            fields: args.expr_fields[header..values_end].to_vec(),
            order_bys,
            ignore_nulls: self.ignore_nulls,
        });
        if inner.udaf.groups_accumulator_supported(inner.args()) {
            inner.udaf.create_groups_accumulator(inner.args())
        } else {
            Ok(Box::new(GroupsAccumulatorAdapter::new(move || {
                inner.udaf.accumulator(inner.args())
            })))
        }
    }

    fn groups(&self, args: &AccumulatorArgs) -> Result<RasterGroups> {
        let pixels = self.pixels();
        let header = self.header();
        let values_end = self.values_end(args.exprs.len());

        let width = eval_dim(&args.exprs[pixels], "width")?;
        let height = if self.binned_y {
            eval_dim(&args.exprs[pixels + 1], "height")?
        } else {
            Some(1)
        };
        match resolve_dimensions(width, height, self.binned_y, self.max_cells)? {
            GridSpec::Sized(grid) => {
                let mut groups = SizedGroups {
                    inner: self.inner_accumulator(args)?,
                    grid,
                    types: args.expr_fields[header..]
                        .iter()
                        .map(|field| field.data_type().clone())
                        .collect(),
                    groups: 0,
                    indices: Vec::new(),
                    inside: Vec::new(),
                };
                groups.touch(0)?;
                Ok(RasterGroups::Sized(groups))
            }
            spec @ (GridSpec::Empty | GridSpec::Null) => {
                let inner_fields = &args.expr_fields[header..values_end];
                let inner_return_field = self.inner.return_field(inner_fields)?;
                let return_type = inner_return_field.data_type().clone();
                let ordering = ordering_fields(args.name, &args.expr_fields[values_end..]);
                let state_types = self
                    .inner
                    .state_fields(StateFieldsArgs {
                        name: args.name,
                        input_fields: inner_fields,
                        return_field: inner_return_field,
                        ordering_fields: &ordering,
                        is_distinct: false,
                    })?
                    .into_iter()
                    .map(|field| field.data_type().clone())
                    .collect();
                Ok(RasterGroups::Degenerate {
                    return_type,
                    state_types,
                    null: matches!(spec, GridSpec::Null),
                    groups: 0,
                })
            }
        }
    }
}

/// What the inner aggregate's accumulators take: its arguments' expressions over the query's
/// input, and the expressions of its ordering values.
struct InnerArgs {
    udaf: Arc<AggregateUDF>,
    return_field: FieldRef,
    schema: Schema,
    exprs: Vec<Arc<dyn PhysicalExpr>>,
    fields: Vec<FieldRef>,
    order_bys: Vec<PhysicalSortExpr>,
    ignore_nulls: bool,
}

impl InnerArgs {
    fn args(&self) -> AccumulatorArgs<'_> {
        AccumulatorArgs {
            return_field: self.return_field.clone(),
            schema: &self.schema,
            ignore_nulls: self.ignore_nulls,
            order_bys: &self.order_bys,
            is_reversed: false,
            name: self.udaf.name(),
            is_distinct: false,
            exprs: &self.exprs,
            expr_fields: &self.fields,
        }
    }
}

impl AggregateUDFImpl for RasterizeUdaf {
    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    /// Pixels are `Float32`, dimensions are `Int64`, and the inner aggregate coerces its own
    /// arguments.
    fn coerce_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        let pixels = self.pixels();
        let header = self.header();
        if types.len() < header + self.ordering.len() {
            return plan_err!(
                "{} expects at least {} arguments, found {}",
                self.name,
                header + self.ordering.len(),
                types.len()
            );
        }
        let values_end = self.values_end(types.len());
        let mut coerced = vec![DataType::Float32; pixels];
        for dim_type in &types[pixels..header] {
            if !dim_type.is_numeric() && dim_type != &DataType::Null {
                return plan_err!("raster dimension must be an integer, not {dim_type}");
            }
            coerced.push(DataType::Int64);
        }
        let fields: Vec<FieldRef> = types[header..values_end]
            .iter()
            .map(|data_type| Arc::new(Field::new("", data_type.clone(), true)))
            .collect();
        coerced.extend(
            fields_with_udf(&fields, self.inner.as_ref())?
                .iter()
                .map(|field| field.data_type().clone()),
        );
        coerced.extend_from_slice(&types[values_end..]);
        Ok(coerced)
    }

    fn return_type(&self, _types: &[DataType]) -> Result<DataType> {
        internal_err!("a raster's type comes from its fields")
    }

    /// A list with a value of the inner aggregate for each cell.
    fn return_field(&self, fields: &[FieldRef]) -> Result<FieldRef> {
        let values = &fields[self.header()..self.values_end(fields.len())];
        let inner = self.inner.return_field(values)?;
        let list = DataType::new_list(inner.data_type().clone(), true);
        Ok(Arc::new(Field::new(self.name(), list, true)))
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let fields = args.input_fields;
        let values_end = self.values_end(fields.len());
        let values = &fields[self.header()..values_end];
        let ordering = ordering_fields(args.name, &fields[values_end..]);
        let inner = self.inner.state_fields(StateFieldsArgs {
            name: args.name,
            input_fields: values,
            return_field: self.inner.return_field(values)?,
            ordering_fields: &ordering,
            is_distinct: false,
        })?;
        Ok(inner
            .iter()
            .map(|field| {
                let list = DataType::new_list(field.data_type().clone(), true);
                Arc::new(Field::new(field.name(), list, true))
            })
            .collect())
    }

    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(RasterAccumulator {
            groups: Mutex::new(self.groups(&args)?),
            zeros: Vec::new(),
        }))
    }

    fn groups_accumulator_supported(&self, _args: AccumulatorArgs) -> bool {
        true
    }

    fn create_groups_accumulator(
        &self,
        args: AccumulatorArgs,
    ) -> Result<Box<dyn GroupsAccumulator>> {
        Ok(Box::new(self.groups(&args)?))
    }
}

/// The query's groups: either a positive dense grid, or a degenerate zero-cell / NULL grid that
/// never instantiates the inner accumulator.
enum RasterGroups {
    Sized(SizedGroups),
    Degenerate {
        return_type: DataType,
        state_types: Vec<DataType>,
        null: bool,
        groups: usize,
    },
}

impl RasterGroups {
    /// Hold at least `groups` groups, each with a grid of inner groups that no row reached.
    fn reserve(&mut self, total_groups: usize) -> Result<()> {
        match self {
            Self::Sized(sized) => sized.reserve(total_groups),
            Self::Degenerate { groups, .. } => {
                *groups = (*groups).max(total_groups);
                Ok(())
            }
        }
    }
}

impl GroupsAccumulator for RasterGroups {
    fn update_batch(
        &mut self,
        values: &[ArrayRef],
        group_indices: &[usize],
        opt_filter: Option<&BooleanArray>,
        total_num_groups: usize,
    ) -> Result<()> {
        match self {
            Self::Sized(sized) => {
                sized.update_batch(values, group_indices, opt_filter, total_num_groups)
            }
            Self::Degenerate { groups, .. } => {
                *groups = (*groups).max(total_num_groups);
                Ok(())
            }
        }
    }

    fn evaluate(&mut self, emit_to: EmitTo) -> Result<ArrayRef> {
        match self {
            Self::Sized(sized) => sized.evaluate(emit_to),
            Self::Degenerate {
                return_type,
                null,
                groups,
                ..
            } => {
                let emitted = emit_groups(groups, emit_to);
                Ok(empty_lists(std::slice::from_ref(return_type), emitted, *null)?.remove(0))
            }
        }
    }

    fn state(&mut self, emit_to: EmitTo) -> Result<Vec<ArrayRef>> {
        match self {
            Self::Sized(sized) => sized.state(emit_to),
            Self::Degenerate {
                state_types,
                null,
                groups,
                ..
            } => {
                let emitted = emit_groups(groups, emit_to);
                empty_lists(state_types, emitted, *null)
            }
        }
    }

    fn merge_batch(
        &mut self,
        values: &[ArrayRef],
        group_indices: &[usize],
        total_num_groups: usize,
    ) -> Result<()> {
        match self {
            Self::Sized(sized) => sized.merge_batch(values, group_indices, total_num_groups),
            Self::Degenerate { null, groups, .. } => {
                let lists: Vec<&ListArray> = values
                    .iter()
                    .map(|values| values.as_list::<i32>())
                    .collect();
                for row in 0..group_indices.len() {
                    if *null {
                        if lists.iter().any(|list| !list.is_null(row)) {
                            return internal_err!(
                                "unexpected non-null raster state for null dimensions"
                            );
                        }
                    } else if lists
                        .iter()
                        .any(|list| list.is_null(row) || !list.value(row).is_empty())
                    {
                        return internal_err!("expected empty raster state for zero dimensions");
                    }
                }
                *groups = (*groups).max(total_num_groups);
                Ok(())
            }
        }
    }

    /// Partial aggregation passes each row on as its own group's state only when the query's
    /// groups don't reduce the rows, and a raster keeps a whole grid for each group.
    fn convert_to_state(
        &self,
        _values: &[ArrayRef],
        _opt_filter: Option<&BooleanArray>,
    ) -> Result<Vec<ArrayRef>> {
        not_impl_err!("a raster keeps a grid for each group, so its groups can't be rows")
    }

    fn size(&self) -> usize {
        match self {
            Self::Sized(sized) => sized.size(),
            Self::Degenerate { .. } => 0,
        }
    }
}

impl fmt::Debug for RasterGroups {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sized(sized) => f
                .debug_struct("RasterGroups::Sized")
                .field("grid", &sized.grid)
                .field("groups", &sized.groups)
                .finish_non_exhaustive(),
            Self::Degenerate { null, groups, .. } => f
                .debug_struct("RasterGroups::Degenerate")
                .field("null", null)
                .field("groups", groups)
                .finish_non_exhaustive(),
        }
    }
}

fn emit_groups(groups: &mut usize, emit_to: EmitTo) -> usize {
    match emit_to {
        EmitTo::All => std::mem::take(groups),
        EmitTo::First(count) => {
            *groups -= count;
            count
        }
    }
}

/// The query's groups, each with a dense grid of the inner aggregate's groups: cell `c` of group
/// `g` is the inner group `g * cells + c`.
struct SizedGroups {
    inner: Box<dyn GroupsAccumulator>,
    grid: Grid,
    /// The types of the inner aggregate's arguments and ordering values.
    types: Vec<DataType>,
    /// The groups that the accumulator holds.
    groups: usize,
    /// The inner groups of a batch's rows, and whether each row lies inside the grid, reused
    /// from batch to batch.
    indices: Vec<usize>,
    inside: Vec<bool>,
}

impl SizedGroups {
    /// Size the inner state for `groups` groups, with an empty batch that a filter marks.
    ///
    /// While every inner group so far has a value, DataFusion's `NullState` takes a batch
    /// without a filter or nulls to give a value to every group below its total, as it does when
    /// a hash table numbers the groups. A grid's cells that no row reached have no value, so the
    /// filtered batch makes `NullState` track which groups have values from the start.
    fn touch(&mut self, groups: usize) -> Result<()> {
        let empty: Vec<ArrayRef> = self.types.iter().map(new_empty_array).collect();
        let filter = BooleanArray::from(Vec::<bool>::new());
        self.inner
            .update_batch(&empty, &[], Some(&filter), groups * self.grid.cells())
    }

    fn reserve(&mut self, groups: usize) -> Result<()> {
        if groups > self.groups {
            self.touch(groups)?;
            self.groups = groups;
        }
        Ok(())
    }

    /// `arrays`, `groups * cells` long, as one list for each group.
    fn lists(&self, arrays: Vec<ArrayRef>, groups: usize) -> Result<Vec<ArrayRef>> {
        let offsets = OffsetBuffer::from_lengths(std::iter::repeat_n(self.grid.cells(), groups));
        arrays
            .into_iter()
            .map(|values| {
                let field = Arc::new(Field::new_list_field(values.data_type().clone(), true));
                Ok(Arc::new(ListArray::try_new(field, offsets.clone(), values, None)?) as ArrayRef)
            })
            .collect()
    }

    fn emit(&mut self, emit_to: EmitTo) -> (EmitTo, usize) {
        let emitted = emit_groups(&mut self.groups, emit_to);
        let inner = match emit_to {
            EmitTo::All => EmitTo::All,
            EmitTo::First(_) => EmitTo::First(emitted * self.grid.cells()),
        };
        (inner, emitted)
    }

    fn update_batch(
        &mut self,
        values: &[ArrayRef],
        group_indices: &[usize],
        opt_filter: Option<&BooleanArray>,
        total_num_groups: usize,
    ) -> Result<()> {
        let grid = self.grid;
        let cells = grid.cells();
        let x = cast(&values[0], &DataType::Float32)?;
        let x = x.as_primitive::<Float32Type>();
        let y = grid
            .binned_y
            .then(|| cast(&values[1], &DataType::Float32))
            .transpose()?;
        let y = y.as_ref().map(|y| y.as_primitive::<Float32Type>());
        let rows = x.len();
        let (xs, ys) = (x.values(), y.map(|y| y.values()));
        let (width, height) = (grid.width, grid.height);
        let (right, bottom) = (width as f32, height as f32);
        self.indices.clear();
        self.indices.reserve(rows);
        self.inside.clear();
        self.inside.reserve(rows);
        for (row, &group) in group_indices.iter().enumerate() {
            let px = xs[row];
            let mut inside = px >= 0.0 && px <= right;
            let mut cell = (px as usize).min(width - 1);
            if let Some(ys) = ys {
                let py = ys[row];
                inside &= py >= 0.0 && py <= bottom;
                cell += (py as usize).min(height - 1) * width;
            }
            self.indices
                .push(group * cells + cell * usize::from(inside));
            self.inside.push(inside);
        }
        // Rows outside the grid, rows without pixels, and rows that the aggregate's filter drops
        // update nothing.
        let mut keep = BooleanBuffer::from(self.inside.as_slice());
        for nulls in [x.nulls(), y.and_then(|y| y.nulls())].into_iter().flatten() {
            keep = &keep & nulls.inner();
        }
        if let Some(filter) = opt_filter {
            keep = &keep & filter.values();
            if let Some(nulls) = filter.nulls() {
                keep = &keep & nulls.inner();
            }
        }
        let filter = (keep.count_set_bits() < rows).then(|| BooleanArray::new(keep, None));
        self.inner.update_batch(
            &values[grid.header()..],
            &self.indices,
            filter.as_ref(),
            total_num_groups * cells,
        )?;
        self.groups = self.groups.max(total_num_groups);
        Ok(())
    }

    fn evaluate(&mut self, emit_to: EmitTo) -> Result<ArrayRef> {
        let (inner_emit, groups) = self.emit(emit_to);
        let plane = self.inner.evaluate(inner_emit)?;
        self.touch(self.groups)?;
        Ok(self.lists(vec![plane], groups)?.remove(0))
    }

    fn state(&mut self, emit_to: EmitTo) -> Result<Vec<ArrayRef>> {
        let (inner_emit, groups) = self.emit(emit_to);
        let states = self.inner.state(inner_emit)?;
        self.touch(self.groups)?;
        self.lists(states, groups)
    }

    fn merge_batch(
        &mut self,
        values: &[ArrayRef],
        group_indices: &[usize],
        total_num_groups: usize,
    ) -> Result<()> {
        let cells = self.grid.cells();
        let lists: Vec<&ListArray> = values
            .iter()
            .map(|values| values.as_list::<i32>())
            .collect();
        for (row, &group) in group_indices.iter().enumerate() {
            let states: Vec<ArrayRef> = lists.iter().map(|list| list.value(row)).collect();
            if lists.iter().any(|list| list.is_null(row)) || states.iter().any(|s| s.len() != cells)
            {
                return internal_err!("a raster state holds a value for each of its {cells} cells");
            }
            self.indices.clear();
            self.indices.extend(group * cells..(group + 1) * cells);
            self.inner
                .merge_batch(&states, &self.indices, total_num_groups * cells)?;
        }
        self.groups = self.groups.max(total_num_groups);
        Ok(())
    }

    fn size(&self) -> usize {
        self.inner.size() + self.indices.capacity() * size_of::<usize>() + self.inside.capacity()
    }
}

/// The accumulator of a query without groups: one group. An accumulator is `Sync`, and the
/// inner groups accumulator isn't, so a mutex holds the groups, which the accumulator's `&mut`
/// methods reach without locking.
#[derive(Debug)]
struct RasterAccumulator {
    groups: Mutex<RasterGroups>,
    /// The group of each row of a batch, reused from batch to batch.
    zeros: Vec<usize>,
}

impl RasterAccumulator {
    fn parts(&mut self) -> (&mut RasterGroups, &mut Vec<usize>) {
        let Self { groups, zeros } = self;
        (
            groups.get_mut().unwrap_or_else(PoisonError::into_inner),
            zeros,
        )
    }
}

impl Accumulator for RasterAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let rows = values[0].len();
        let (groups, zeros) = self.parts();
        zeros.resize(rows, 0);
        groups.update_batch(values, &zeros[..rows], None, 1)
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let rows = states[0].len();
        let (groups, zeros) = self.parts();
        zeros.resize(rows, 0);
        groups.merge_batch(states, &zeros[..rows], 1)
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        let (groups, _) = self.parts();
        groups.reserve(1)?;
        groups
            .state(EmitTo::All)?
            .iter()
            .map(|state| ScalarValue::try_from_array(state, 0))
            .collect()
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let (groups, _) = self.parts();
        groups.reserve(1)?;
        ScalarValue::try_from_array(&groups.evaluate(EmitTo::All)?, 0)
    }

    fn size(&self) -> usize {
        let groups = self.groups.lock().unwrap_or_else(PoisonError::into_inner);
        groups.size() + self.zeros.capacity() * size_of::<usize>()
    }
}
