//! Consolidated integration tests.

#[path = "common/mod.rs"]
mod common;
#[path = "pass/mod.rs"]
mod pass;

#[path = "it/aggregate_params.rs"]
mod aggregate_params;

#[path = "it/argument_titles.rs"]
mod argument_titles;

#[path = "it/array_functions.rs"]
mod array_functions;

#[path = "it/bake.rs"]
mod bake;

#[path = "it/bit_functions.rs"]
mod bit_functions;

#[path = "it/call_parity.rs"]
mod call_parity;

#[path = "it/cast_string.rs"]
mod cast_string;

#[path = "it/catalog.rs"]
mod catalog;

#[path = "it/channel_forwarding.rs"]
mod channel_forwarding;

#[path = "it/chart_data.rs"]
mod chart_data;

#[path = "it/chart_lowering.rs"]
mod chart_lowering;

#[path = "it/charts.rs"]
mod charts;

#[path = "it/components.rs"]
mod components;

#[path = "it/composition.rs"]
mod composition;

#[path = "it/conformance.rs"]
mod conformance;

#[path = "it/constructors.rs"]
mod constructors;

#[path = "it/defaults.rs"]
mod defaults;

#[path = "it/event_streams.rs"]
mod event_streams;

#[path = "it/events.rs"]
mod events;

#[path = "it/format.rs"]
mod format;

#[path = "it/formats.rs"]
mod formats;

#[path = "it/functions.rs"]
mod functions;

#[path = "it/generics.rs"]
mod generics;

#[path = "it/geo.rs"]
mod geo;

#[path = "it/googlesql_queries.rs"]
mod googlesql_queries;

#[path = "it/group_rows.rs"]
mod group_rows;

#[path = "it/group_rows_columns.rs"]
mod group_rows_columns;

#[path = "it/highlight.rs"]
mod highlight;

#[path = "it/interval_families.rs"]
mod interval_families;

#[path = "it/layouts.rs"]
mod layouts;

#[path = "it/library.rs"]
mod library;

#[path = "it/lifting.rs"]
mod lifting;

#[path = "it/lod_group_by.rs"]
mod lod_group_by;

#[path = "it/mark_datashade.rs"]
mod mark_datashade;

#[path = "it/mark_detail.rs"]
mod mark_detail;

#[path = "it/mark_geo_datashade.rs"]
mod mark_geo_datashade;

#[path = "it/mark_raster.rs"]
mod mark_raster;

#[path = "it/marks.rs"]
mod marks;

#[path = "it/match_recognize.rs"]
mod match_recognize;

#[path = "it/module_tables.rs"]
mod module_tables;

#[path = "it/nested_band_tuples.rs"]
mod nested_band_tuples;

#[path = "it/numeric_functions.rs"]
mod numeric_functions;

#[path = "it/operators.rs"]
mod operators;

#[path = "it/parts.rs"]
mod parts;

#[path = "it/percentile.rs"]
mod percentile;

#[path = "it/pipe_if.rs"]
mod pipe_if;

#[path = "it/pipeline.rs"]
mod pipeline;

#[path = "it/planner.rs"]
mod planner;

#[path = "it/preaggregate.rs"]
mod preaggregate;

#[path = "it/project.rs"]
mod project;

#[path = "it/rasterize.rs"]
mod rasterize;

#[path = "it/re2.rs"]
mod re2;

#[path = "it/recursive.rs"]
mod recursive;

#[path = "it/schedules.rs"]
mod schedules;

#[path = "it/scopes.rs"]
mod scopes;

#[path = "it/scripts.rs"]
mod scripts;

#[path = "it/search.rs"]
mod search;

#[path = "it/selection_sets.rs"]
mod selection_sets;

#[path = "it/selections.rs"]
mod selections;

#[path = "it/spec.rs"]
mod spec;

#[path = "it/standard_imports.rs"]
mod standard_imports;

#[path = "it/statistics.rs"]
mod statistics;

#[path = "it/string_arguments.rs"]
mod string_arguments;

#[path = "it/struct_defaults.rs"]
mod struct_defaults;

#[path = "it/table_functions.rs"]
mod table_functions;

#[path = "it/temporal_functions.rs"]
mod temporal_functions;

#[path = "it/tooltips.rs"]
mod tooltips;

#[path = "it/transforms.rs"]
mod transforms;

#[path = "it/type_aliases.rs"]
mod type_aliases;

#[path = "it/types.rs"]
mod types;

#[path = "it/union_types.rs"]
mod union_types;

#[path = "it/unions.rs"]
mod unions;

#[path = "it/where_modifier.rs"]
mod where_modifier;
