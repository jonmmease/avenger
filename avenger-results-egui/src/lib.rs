//! The result of a chart script in egui, as the window of `avenger view` shows it: one chart
//! that fills its view, or the table of the result, whose chart cells open their charts over the
//! table.
//! [`ResultView`] is the view, which a host shows with what its charts share, [`Shared`]. A table
//! without charts can show from a [`RowSource`], which reads its rows a page at a time.
//!
//! [`ColumnView`] is the view of a column of results: the sections of a file, such as the cells
//! of a document or the queries of a chart script, one under the other, under the headings that
//! lead to them, whose live charts share their selections and the values of their variables.

pub mod charts;
mod column;
pub mod exec;
mod gpu;
mod input;
mod links;
mod live;
pub mod paged;
mod state;
mod table;
mod view;

pub use avenger_chart_app::Layout;
pub use charts::{Images, StaticChart, Surface};
pub use column::{ColumnItem, ColumnSection, ColumnView, SectionContent};
pub use exec::{Exec, Task};
pub use paged::{PagedTable, RowSource, RowStream, PAGE_ROWS};
pub use state::{channel_name, describe_change, plot_name, ChartState, ScaleState};
pub use view::{ResultView, Shared};
