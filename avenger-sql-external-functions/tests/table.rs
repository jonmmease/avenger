use avenger_sql_external_functions::{table::*, ValueType};
use datafusion::{
    arrow::array::{ArrayRef, Int64Array, StringArray, UInt32Array},
    common::{Column, Result},
    execution::{context::SessionContext, TaskContext},
    logical_expr::{ColumnarValue, Extension, LogicalPlan},
    physical_plan::collect,
    physical_planner::{DefaultPhysicalPlanner, PhysicalPlanner},
    prelude::lit,
};
use std::{
    any::Any,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

#[derive(Debug, Default)]
struct Fixture(AtomicUsize);
impl Function for Fixture {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn id(&self) -> String {
        "test".into()
    }
    fn validate(&self, _: &Layout) -> Result<()> {
        Ok(())
    }
    fn invoke(
        &self,
        _: &TaskContext,
        layout: &Layout,
        n: usize,
        args: &[ColumnarValue],
    ) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert!(matches!(args, [ColumnarValue::Scalar(_)]));
        let indices = layout.gather.then(|| {
            UInt32Array::from(if n == 0 {
                vec![]
            } else {
                vec![(n - 1) as u32, 0, 0]
            })
        });
        let len = indices.as_ref().map_or(2, |a| a.len());
        Ok(Reply {
            indices,
            columns: vec![Arc::new(Int64Array::from(vec![11; len]))],
        })
    }
}

fn layout(gather: bool) -> Layout {
    let mut inputs = vec![Role::Scalar(ValueType::Int64)];
    if gather {
        inputs.push(Role::Rows);
    }
    Layout {
        inputs,
        gather,
        outputs: vec![("value".into(), ValueType::Int64)],
    }
}

#[tokio::test]
async fn generator_and_gather_invoke_once_even_for_empty_input() -> Result<()> {
    let ctx = SessionContext::new();
    use datafusion::logical_expr::LogicalPlanBuilder;
    let source = |present, v| LogicalPlanBuilder::empty(present).project(vec![lit(v).alias("x")]);
    for (input, expected) in [
        (None, 2),
        (Some(source(false, 1i64)?.build()?), 0),
        (
            Some(
                source(true, 1i64)?
                    .union(source(true, 2i64)?.build()?)?
                    .build()?,
            ),
            3,
        ),
    ] {
        let function = Arc::new(Fixture::default());
        let mut output = vec![("v".into(), Output::Added(0))];
        if input.is_some() {
            output.push(("original".into(), Output::Forward(Column::from_name("x"))));
        }
        let call = Call {
            occurrence: 0,
            layout: layout(input.is_some()),
            output,
            order: vec![],
        };
        let node = Node::try_new(function.clone(), call, input, vec![lit(4i64)])?;
        let plan = LogicalPlan::Extension(Extension {
            node: Arc::new(node),
        });
        let physical = DefaultPhysicalPlanner::with_extension_planners(vec![Arc::new(Planner)])
            .create_physical_plan(&plan, &ctx.state())
            .await?;
        let result = collect(physical, ctx.task_ctx()).await?;
        assert_eq!(function.0.load(Ordering::SeqCst), 1);
        assert_eq!(result.iter().map(|b| b.num_rows()).sum::<usize>(), expected);
        if expected == 3 {
            let data = result[0]
                .column(1)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            assert_eq!(data.values().as_ref(), &[2, 1, 1]);
        }
    }
    Ok(())
}

#[test]
fn every_output_and_index_is_checked() {
    let value = Arc::new(Int64Array::from(vec![7])) as ArrayRef;
    for indices in [
        None,
        Some(UInt32Array::from(vec![None])),
        Some(UInt32Array::from(vec![2])),
        Some(UInt32Array::from(vec![0, 0])),
    ] {
        let reply = Reply {
            indices,
            columns: vec![value.clone()],
        };
        assert!(reply.validate(&layout(true), 2).is_err());
    }
    let wrong = Reply {
        indices: None,
        columns: vec![Arc::new(StringArray::from(vec!["bad"]))],
    };
    assert!(wrong.validate(&layout(false), 0).is_err());
}
