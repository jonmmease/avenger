//! Pixel rasters of a DataFusion [`LogicalPlan`]'s or [`DataFrame`]'s rows.
//!
//! [`Rasterize`] maps each row's x, and optionally its y, to pixels through avenger-scales'
//! scales, and aggregates the rows of each pixel cell with any DataFusion aggregate, such as
//! `count`, `avg`, or a `first_value` ordered by another column. Each partition aggregates its
//! rows into a dense grid of the aggregate's own groups state, with no hash table, and the
//! final aggregation merges the partitions' grids.
//!
//! [`RasterAxis`] takes runtime expressions for pixel counts (which must not reference input
//! columns) and optional domains (omitted domains auto-fit via `avenger-scales`), so a single
//! planned [`LogicalPlan`] can be rebound across resize, pan, and zoom via
//! `LogicalPlan::with_param_values`. Output columns are `List<T>` values preserving each inner
//! aggregate's native Arrow element type; [`Rasterize::pack`] converts them to dense
//! `Float64Array` planes for a given `(width, height)`.

mod udaf;

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use arrow::array::{
    new_empty_array, Array, ArrayRef, AsArray, Float64Array, ListArray, RecordBatch,
};
use arrow::buffer::OffsetBuffer;
use arrow::compute::{cast, SortOptions};
use arrow::datatypes::{DataType, Field, Float64Type};
use avenger_scales::datafusion::{config_expr, fit_expr, scale_expr, summary_expr};
use avenger_scales::scalar::Scalar;
use avenger_scales::scales::domain_summary::{
    CategoryOptions, DomainOptions, IntervalOptions, SummaryKind,
};
use avenger_scales::scales::{ConfiguredScale, DomainKind, ScaleConfig, ScaleContext, ScaleImpl};
use datafusion::common::{internal_err, plan_err, Column, DFSchema, Result, ScalarValue};
use datafusion::functions::core::expr_fn::{get_field, named_struct};
use datafusion::functions_nested::expr_fn::make_array;
use datafusion::logical_expr::expr::{AggregateFunction, NullTreatment};
use datafusion::logical_expr::expr_fn::scalar_subquery;
use datafusion::logical_expr::{
    cast as cast_expr, lit, AggregateUDF, Expr, ExprSchemable, LogicalPlan, LogicalPlanBuilder,
};
use datafusion::prelude::DataFrame;

use crate::udaf::RasterizeUdaf;
pub use crate::udaf::DEFAULT_MAX_CELLS;

/// One axis of a raster grid: the expression to bin, its scale, its pixel count, and an optional
/// domain expression. When no domain is set, the query fits the domain to the input rows through
/// `avenger-scales`.
#[derive(Debug, Clone)]
pub struct RasterAxis {
    values: Expr,
    scale: Arc<dyn ScaleImpl>,
    options: HashMap<String, Scalar>,
    domain: Option<Expr>,
    size: Expr,
}

/// A constant `List` literal expression holding `values`.
fn list_literal(values: &ArrayRef) -> Expr {
    let field = Arc::new(Field::new_list_field(values.data_type().clone(), true));
    let offsets = OffsetBuffer::from_lengths([values.len()]);
    let list = ListArray::new(field, offsets, values.clone(), None);
    lit(ScalarValue::List(Arc::new(list)))
}

/// The summary aggregate and post-aggregate domain expression for auto-fitting one [`RasterAxis`].
#[derive(Debug, Clone)]
pub struct DomainFit {
    /// Pure `SummaryUdaf` aggregate expression over the input rows.
    pub summary: Expr,
    /// Scalar expression `get_field(fit_expr(summary_col), "domain")` over the summary column.
    pub domain: Expr,
    /// Exact Arrow `Field` of the fitted domain list.
    pub field: Field,
}

impl RasterAxis {
    /// An axis that bins `values` through `scale` into `size` pixels.
    ///
    /// `size` must not depend on input columns. Call [`RasterAxis::with_domain`] to specify an
    /// explicit domain expression (such as a list literal or placeholder); otherwise the query
    /// auto-fits the domain to the input rows.
    pub fn new(values: Expr, scale: Arc<dyn ScaleImpl>, size: Expr) -> Self {
        Self {
            values,
            scale,
            options: HashMap::new(),
            domain: None,
            size,
        }
    }

    /// An axis initialized from a [`ConfiguredScale`]'s implementation, options, and domain (if
    /// non-empty), binning into `size` pixels.
    pub fn from_scale(values: Expr, scale: &ConfiguredScale, size: Expr) -> Self {
        let domain = (!scale.config.domain.is_empty()).then(|| list_literal(&scale.config.domain));
        Self {
            values,
            scale: scale.scale_impl.clone(),
            options: scale.config.options.clone(),
            domain,
            size,
        }
    }

    /// Set the domain expression (expected to evaluate to a `List` compatible with the scale).
    pub fn with_domain(mut self, domain: Expr) -> Self {
        self.domain = Some(domain);
        self
    }

    /// Replace the scale's options map. `clamp` is always forced off during binning.
    pub fn with_options(mut self, options: HashMap<String, Scalar>) -> Self {
        self.options = options;
        self
    }

    /// Set a single scale option. `clamp` is always forced off during binning.
    pub fn with_option(mut self, name: impl Into<String>, value: Scalar) -> Self {
        self.options.insert(name.into(), value);
        self
    }

    /// The axis's options with `clamp` forced off when the scale defines it.
    fn options_without_clamp(&self) -> HashMap<String, Scalar> {
        let mut options = self.options.clone();
        if self
            .scale
            .option_definitions()
            .iter()
            .any(|option| option.name == "clamp")
        {
            options.insert("clamp".to_string(), false.into());
        }
        options
    }

    /// The axis's `options` struct literal, built through `avenger-scales`'s own encoding.
    fn options_literal(&self) -> Result<Expr> {
        let dummy = ScaleConfig {
            domain: new_empty_array(&DataType::Float64),
            range: new_empty_array(&DataType::Float64),
            options: self.options_without_clamp(),
            context: ScaleContext::default(),
        };
        let config = config_expr(&dummy)?;
        let Expr::Literal(ScalarValue::Struct(struct_array), _) = config else {
            return internal_err!("avenger-scales config_expr returns a struct literal");
        };
        let Some(options) = struct_array.column_by_name("options") else {
            return internal_err!("avenger-scales config struct has no options field");
        };
        let Some(options_struct) = options.as_struct_opt() else {
            return internal_err!("avenger-scales options field is a struct");
        };
        Ok(lit(ScalarValue::Struct(Arc::new(options_struct.clone()))))
    }

    /// Builds the summary aggregate and post-aggregate fitted-domain expression for this axis.
    ///
    /// Callers embedding multiple auto-fitted axes in one query can aggregate all `summary`
    /// expressions in a single scan and evaluate each `domain` expression over its summary column
    /// (passed as `summary_col`).
    pub fn domain_fit(&self, schema: &DFSchema, summary_col: Expr) -> Result<DomainFit> {
        let domain_type = match self.scale.domain_kind() {
            DomainKind::Numeric => DataType::Float64,
            _ => self.values.get_type(schema)?,
        };
        let configured = ConfiguredScale {
            scale_impl: self.scale.clone(),
            config: ScaleConfig {
                domain: new_empty_array(&domain_type),
                range: Arc::new(Float64Array::from(vec![0.0, 1.0])),
                options: self.options_without_clamp(),
                context: ScaleContext::default(),
            },
        };
        let domain_options = match self.scale.summary_kind() {
            Some(SummaryKind::Interval) => DomainOptions::Interval(IntervalOptions {
                zero: false,
                nice: None,
                ..Default::default()
            }),
            Some(SummaryKind::Categories) => DomainOptions::Categories(CategoryOptions::default()),
            Some(SummaryKind::Sample) => DomainOptions::Sample,
            None => {
                return plan_err!(
                    "{} scale requires an explicit domain",
                    self.scale.scale_type()
                );
            }
        };
        let summary = summary_expr(&configured, self.values.clone(), None)?;
        let field = get_field(
            fit_expr(&configured, summary.clone(), &domain_options)?,
            "domain",
        )
        .to_field(schema)?
        .1
        .as_ref()
        .clone();
        let domain = get_field(
            fit_expr(&configured, summary_col, &domain_options)?,
            "domain",
        );
        Ok(DomainFit {
            summary,
            domain,
            field,
        })
    }

    /// The explicit domain expression, or a scalar subquery that auto-fits the domain to `input`.
    fn resolve_domain(&self, input: &LogicalPlan) -> Result<Expr> {
        if let Some(domain) = &self.domain {
            return Ok(domain.clone());
        }
        let fit = self.domain_fit(
            input.schema(),
            Expr::Column(Column::new_unqualified("__summary")),
        )?;
        let fit_plan = LogicalPlanBuilder::from(input.clone())
            .aggregate(Vec::<Expr>::new(), vec![fit.summary.alias("__summary")])?
            .project(vec![fit.domain.alias("__domain")])?
            .build()?;
        Ok(scalar_subquery(Arc::new(fit_plan)))
    }

    /// The values' pixels through the scale, with `domain`, the range from `0` to `size` (or
    /// `size` to `0` when `flip` is true), and no clamp.
    fn pixels(&self, domain: Expr, flip: bool) -> Result<Expr> {
        let size_f64 = cast_expr(self.size.clone(), DataType::Float64);
        let range = match flip {
            false => make_array(vec![lit(0.0_f64), size_f64]),
            true => make_array(vec![size_f64, lit(0.0_f64)]),
        };
        let config = named_struct(vec![
            lit("domain"),
            domain,
            lit("range"),
            range,
            lit("options"),
            self.options_literal()?,
        ]);
        scale_expr(self.scale.as_ref(), self.values.clone(), config)
    }
}

/// Rasterizes a DataFusion [`LogicalPlan`]'s or [`DataFrame`]'s rows: bins them into a grid of
/// pixel cells and aggregates the rows of each cell.
///
/// The query sets each scale's range to the grid's pixels: x from 0 at the left to the grid's
/// width, and y from the grid's height at the bottom to 0 at the top, so row 0 of a raster is
/// its top. It also turns each scale's `clamp` option off, so rows outside the scales' domains
/// count nowhere. A row's cell is its floored pixels, and a row at the grid's far edge counts in
/// the last cell.
#[derive(Debug, Clone)]
pub struct Rasterize {
    x: RasterAxis,
    y: Option<RasterAxis>,
    max_cells: usize,
    aggregates: Vec<Expr>,
    group_by: Vec<Expr>,
}

impl Rasterize {
    /// A query that bins rows by `x` into a raster one row high.
    pub fn new(x: RasterAxis) -> Self {
        Self {
            x,
            y: None,
            max_cells: DEFAULT_MAX_CELLS,
            aggregates: Vec::new(),
            group_by: Vec::new(),
        }
    }

    /// Bin rows by `y` for the vertical dimension as well.
    pub fn with_y(mut self, y: RasterAxis) -> Self {
        self.y = Some(y);
        self
    }

    /// Override the maximum number of cells (`width * height`) allowed in a single raster grid.
    pub fn with_max_cells(mut self, max_cells: usize) -> Self {
        self.max_cells = max_cells;
        self
    }

    /// Aggregate each cell's rows with `aggregate`, an aggregate expression, into the next plane.
    /// Its `FILTER`, `ORDER BY`, and null treatment apply within each cell. DISTINCT aggregates
    /// and aggregates that need their rows in order, other than WITHIN GROUP aggregates such as
    /// percentiles, aren't supported.
    ///
    /// An outer [`Expr::Alias`] name is preserved as the output column name.
    pub fn aggregate(mut self, aggregate: Expr) -> Self {
        self.aggregates.push(aggregate);
        self
    }

    /// Make a raster for each value of `expr`, as well as each other group-by expression. Each
    /// group holds a grid in each partition, so group-by expressions take few values, such as
    /// facets. A query whose groups are nearly as many as its rows fails, since DataFusion then
    /// passes rows to the final aggregation as their own groups, which a raster can't do.
    pub fn group_by(mut self, expr: Expr) -> Self {
        self.group_by.push(expr);
        self
    }

    /// Wrap each inner aggregate in a [`RasterizeUdaf`] expression for embedding into an enclosing
    /// aggregate plan.
    ///
    /// Requires every configured axis to have an explicit domain (e.g. from [`RasterAxis::with_domain`]
    /// or a hoisted [`RasterAxis::domain_fit`] column).
    pub fn aggregate_exprs(&self) -> Result<Vec<Expr>> {
        let x_domain = self.x.domain.as_ref().ok_or_else(|| {
            datafusion::common::plan_datafusion_err!("raster axis requires an explicit domain")
        })?;
        let y_domain = match &self.y {
            Some(y) => Some(y.domain.as_ref().ok_or_else(|| {
                datafusion::common::plan_datafusion_err!("raster axis requires an explicit domain")
            })?),
            None => None,
        };
        let binned_y = self.y.is_some();
        let mut pixels = vec![self.x.pixels(x_domain.clone(), false)?];
        let mut dims = vec![self.x.size.clone()];
        if let (Some(y), Some(y_dom)) = (&self.y, y_domain) {
            pixels.push(y.pixels(y_dom.clone(), true)?);
            dims.push(y.size.clone());
        }
        self.aggregates
            .iter()
            .map(|aggregate| raster_aggregate(aggregate, binned_y, self.max_cells, &pixels, &dims))
            .collect()
    }

    fn build_aggregates(&self, input: &LogicalPlan) -> Result<Vec<Expr>> {
        let x_domain = self.x.resolve_domain(input)?;
        let y_domain = self
            .y
            .as_ref()
            .map(|y| y.resolve_domain(input))
            .transpose()?;
        let binned_y = self.y.is_some();
        let mut pixels = vec![self.x.pixels(x_domain, false)?];
        let mut dims = vec![self.x.size.clone()];
        if let (Some(y), Some(y_dom)) = (&self.y, y_domain) {
            pixels.push(y.pixels(y_dom, true)?);
            dims.push(y.size.clone());
        }
        self.aggregates
            .iter()
            .enumerate()
            .map(|(index, original)| {
                let alias_name = match original {
                    Expr::Alias(alias) => alias.name.clone(),
                    _ => format!("__raster_{index}"),
                };
                Ok(
                    raster_aggregate(original, binned_y, self.max_cells, &pixels, &dims)?
                        .alias(alias_name),
                )
            })
            .collect()
    }

    /// `input`'s rows aggregated by the group-by expressions, returning a [`LogicalPlan`] whose
    /// aggregate columns are `List<T>` values preserving each inner aggregate's native Arrow type.
    pub fn plan(&self, input: LogicalPlan) -> Result<LogicalPlan> {
        let aggregates = self.build_aggregates(&input)?;
        LogicalPlanBuilder::from(input)
            .aggregate(self.group_by.clone(), aggregates)?
            .build()
    }

    /// Convenience wrapper around [`Rasterize::plan`] for a [`DataFrame`].
    pub fn plan_dataframe(&self, df: DataFrame) -> Result<DataFrame> {
        let aggregates = self.build_aggregates(df.logical_plan())?;
        df.aggregate(self.group_by.clone(), aggregates)
    }

    /// The rasters in `batches` for a `width × height` grid: one for each group, ordered by the
    /// groups' values, or one when the query has no group-by expressions.
    pub fn pack(
        &self,
        batches: &[RecordBatch],
        width: usize,
        height: usize,
    ) -> Result<Vec<Raster>> {
        let groups = self.group_by.len();
        let cells = width * height;
        let mut rasters = Vec::new();
        for batch in batches {
            for row in 0..batch.num_rows() {
                let group = (0..groups)
                    .map(|group| ScalarValue::try_from_array(batch.column(group), row))
                    .collect::<Result<Vec<_>>>()?;
                let planes = (0..self.aggregates.len())
                    .map(|plane| {
                        let Some(lists) = batch.column(groups + plane).as_list_opt::<i32>() else {
                            return internal_err!("a raster plan's planes are lists");
                        };
                        if lists.is_null(row) {
                            return internal_err!("cannot pack a NULL raster plane");
                        }
                        let values = cast(&lists.value(row), &DataType::Float64)?;
                        if values.len() != cells {
                            return internal_err!(
                                "a raster plane has {cells} cells, got {}",
                                values.len()
                            );
                        }
                        Ok(values.as_primitive::<Float64Type>().clone())
                    })
                    .collect::<Result<Vec<_>>>()?;
                rasters.push(Raster {
                    group,
                    width,
                    height,
                    planes,
                });
            }
        }
        rasters.sort_by(|a, b| a.group.partial_cmp(&b.group).unwrap_or(Ordering::Equal));
        Ok(rasters)
    }
}

/// `aggregate` over the cells of a grid, which the rows' `pixels` and grid `dims` give.
fn raster_aggregate(
    aggregate: &Expr,
    binned_y: bool,
    max_cells: usize,
    pixels: &[Expr],
    dims: &[Expr],
) -> Result<Expr> {
    // Helpers such as `count_all` alias their aggregate, and callers can alias it again.
    let mut unaliased = aggregate;
    while let Expr::Alias(alias) = unaliased {
        unaliased = alias.expr.as_ref();
    }
    let Expr::AggregateFunction(AggregateFunction { func, params }) = unaliased else {
        return plan_err!("a raster aggregate is an aggregate function, not {aggregate}");
    };
    if params.distinct {
        return plan_err!("raster aggregates can't be DISTINCT, as {aggregate} is");
    }
    // An aggregate that ignores order takes no ordering values, as DataFusion drops its ORDER BY.
    let sensitivity = func.order_sensitivity();
    let order_by = match sensitivity.is_insensitive() {
        true => &[][..],
        false => params.order_by.as_slice(),
    };
    // A WITHIN GROUP aggregate, such as a percentile, takes its ORDER BY's direction and orders
    // its values itself, so it needs no ordered rows.
    if !order_by.is_empty() && sensitivity.hard_requires() && !func.supports_within_group_clause() {
        return plan_err!("{aggregate} needs its rows in order, which raster cells don't keep");
    }
    let ordering = order_by
        .iter()
        .map(|sort| SortOptions {
            descending: !sort.asc,
            nulls_first: sort.nulls_first,
        })
        .collect();
    let ignore_nulls = params.null_treatment == Some(NullTreatment::IgnoreNulls);
    let udaf = RasterizeUdaf::new(func.clone(), binned_y, max_cells, ordering, ignore_nulls);
    let mut args = pixels.to_vec();
    args.extend(dims.iter().cloned());
    args.extend(params.args.iter().cloned());
    args.extend(order_by.iter().map(|sort| sort.expr.clone()));
    Ok(Expr::AggregateFunction(AggregateFunction::new_udf(
        Arc::new(AggregateUDF::new_from_impl(udaf)),
        args,
        false,
        params.filter.clone(),
        Vec::new(),
        None,
    )))
}

/// One group's aggregates over the grid's cells.
#[derive(Debug, Clone)]
pub struct Raster {
    /// The values of the query's group-by expressions, in their order.
    pub group: Vec<ScalarValue>,
    pub width: usize,
    pub height: usize,
    /// One plane for each of the query's aggregates, in their order, with the cell at column `c`
    /// and row `r` at `r * width + c`. A cell that no row reached holds the aggregate's value
    /// over no rows: 0 for `count`, and no value for aggregates such as `avg` and `first_value`.
    pub planes: Vec<Float64Array>,
}
