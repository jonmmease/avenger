//! A live chart graph over events against the batch plan, timed: each frame of a session of 60
//! frames a second goes to the graph, as a host pushes them, and at sessions of 1,000 to 100,000
//! events, frames with events time the push of the frame and the run of the graph after it, and
//! the batch plan of the query over the log. Each frame of the batch's sample also checks the
//! rows of the graph. The table goes to `tests/output/event_benchmark.md`.
//!
//! ```bash
//! cargo test --release -p avenger-query-graph --test event_benchmark -- --ignored --nocapture
//! ```

mod common;

use std::time::{Duration, Instant};

use common::{
    events::{batches, chart_rows, charts, context, log, plan, reference, session},
    rows, store,
};
use datafusion::arrow::array::RecordBatch;

const QUERIES: &[(&str, &str)] = &[
    (
        "counters",
        "FROM events |> AGGREGATE COUNT(*) AS n, COUNTIF(type = 'click') AS clicks, MAX(ts) AS last",
    ),
    (
        "hot targets",
        "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY target |> WHERE n >= 3 |> AGGREGATE COUNT(*) AS hot_targets",
    ),
    (
        "last click",
        "FROM events |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT target, x, y",
    ),
    (
        "last pointer position",
        "FROM events |> WHERE type = 'pointermove' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT x, y",
    ),
    (
        "drag brush",
        "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves, MAX(seq) AS last_seq PATTERN (dn mv* up?) DEFINE dn AS type = 'pointerdown' AND inside, mv AS type = 'pointermove', up AS type = 'pointerup') |> WHERE moves > 0 |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT LEAST(x0, x1) AS lo, GREATEST(x0, x1) AS hi",
    ),
    (
        "brush with double-click clear",
        "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup', 'dblclick') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves, COUNT(clr.seq) > 0 AS cleared, MAX(seq) AS last_seq PATTERN (dn mv* up? | clr) DEFINE dn AS type = 'pointerdown' AND inside, mv AS type = 'pointermove', up AS type = 'pointerup', clr AS type = 'dblclick' AND inside) |> WHERE moves > 0 OR cleared |> ORDER BY last_seq DESC |> LIMIT 1 |> WHERE NOT cleared |> SELECT LEAST(x0, x1) AS lo, GREATEST(x0, x1) AS hi",
    ),
    (
        "total drag time",
        "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.ts) AS t0, LAST(mv.ts) AS t1 PATTERN (dn mv+) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove') |> AGGREGATE SUM(TIMESTAMP_DIFF(t1, t0, MILLISECOND)) AS total_drag_ms, COUNT(*) AS drags",
    ),
    (
        "pauses (NEXT)",
        "FROM events |> WHERE type = 'pointermove' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(p.seq) AS pause_seq PATTERN (p) DEFINE p AS TIMESTAMP_DIFF(NEXT(ts), ts, MILLISECOND) > 400) |> AGGREGATE COUNT(*) AS pauses, MAX(pause_seq) AS last_pause",
    ),
    (
        "flicks (PREV)",
        "FROM events |> WHERE type = 'pointermove' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS moves PATTERN (f{3,}) DEFINE f AS ABS(x - PREV(x)) > 4 AND ABS(x - PREV(x, 2)) > 6) |> AGGREGATE COUNT(*) AS flicks, MAX(moves) AS longest",
    ),
    (
        "three rightmost moves",
        "FROM events |> WHERE type = 'pointermove' |> ORDER BY x DESC, seq DESC |> LIMIT 3 |> SELECT seq, x",
    ),
];

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The median of `times`, in milliseconds.
fn median(times: &mut [Duration]) -> f64 {
    times.sort();
    ms(times[times.len() / 2])
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a benchmark; see the module's docs"]
async fn a_graph_over_events_against_batch() {
    let checkpoints = [1_000usize, 10_000, 100_000];
    let frames: Vec<RecordBatch> = batches(&session(checkpoints[2] + 20_000, 0x5eed, false));
    let (measured, compared) = (300, 30);
    let ctx = context();
    let reference = reference();
    let mut report = String::from(
        "| Query | Events | Batch ms | Push ms, median | Run ms, median | Push and run ms, median | Push and run ms, worst |\n| --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for (name, query) in QUERIES {
        let log = log();
        let plan = plan(query, &log);
        let batch_plan = reference.state().optimize(&plan).unwrap();
        let graph = charts(&ctx, &store(), &log, vec![plan]);
        assert_eq!(graph.batch_plans(), Vec::<String>::new(), "{name}");
        chart_rows(&graph).await;
        let mut index = 0usize;
        for checkpoint in checkpoints {
            // The frames up to the checkpoint, one at a time, as a host pushes them.
            while log.len() < checkpoint {
                let frame = frames[index].clone();
                index += 1;
                graph.push(frame).await.unwrap();
            }
            // Frames with events through the graph, and for the first of them, the batch plan
            // over the log too, timed apart.
            let (mut pushes, mut runs, mut both) = (Vec::new(), Vec::new(), Vec::new());
            let mut batch_time = Duration::ZERO;
            while both.len() < measured {
                let frame = frames[index].clone();
                index += 1;
                if frame.num_rows() == 0 {
                    continue;
                }
                let start = Instant::now();
                graph.push(frame).await.unwrap();
                let pushed = start.elapsed();
                let found = chart_rows(&graph).await.remove(0);
                let elapsed = start.elapsed();
                pushes.push(pushed);
                runs.push(elapsed - pushed);
                both.push(elapsed);
                if both.len() <= compared {
                    let start = Instant::now();
                    let state = reference.state();
                    let physical = state.create_physical_plan(&batch_plan).await.unwrap();
                    let batch = datafusion::physical_plan::collect(physical, state.task_ctx())
                        .await
                        .unwrap();
                    batch_time += start.elapsed();
                    assert_eq!(found, rows(&batch), "{name} at {} events", log.len());
                }
            }
            let batch = ms(batch_time) / compared as f64;
            let worst = ms(*both.iter().max().unwrap());
            let (push, run, total) = (median(&mut pushes), median(&mut runs), median(&mut both));
            eprintln!(
                "{name} @ {}: batch {batch:.2} ms, push {push:.3} ms, run {run:.3} ms",
                log.len()
            );
            report.push_str(&format!(
                "| {name} | {} | {batch:.2} | {push:.3} | {run:.3} | {total:.3} | {worst:.3} |\n",
                log.len()
            ));
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{name}");
    }
    println!("{report}");
    std::fs::create_dir_all("tests/output").unwrap();
    std::fs::write("tests/output/event_benchmark.md", report).unwrap();
}
