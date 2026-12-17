# Offline event traces

Run `cargo test --release -p avenger-cli --test interact` and
`cargo test --release -p avenger-sql-project --test chart_queries`.
The native trace is an interact script. Each `show` records a boundary.
The JSON step's `events` are coalesced host rows. Compare the ordered rows,
`variables` and output at that boundary, including empty arrays. Use
`show events` for the rows since the previous report even when logging was off.
For query inspection of older rows, copy the trace to a fixture table when
retiring `avenger.events`. The annotation snapshot and key and pointer
inspection queries in `interact.rs` currently rely on history.

The graph equivalent is a sequence of deliveries. Each delivery is a vector
of Arrow batches followed by one host update. The two-reader trace in
`chart_queries.rs` varies all four chunk boundaries independently of the
update, checks count and sum of seq, and repeats the draw. For failures
compare the error, last successful output and interval read on retry.
For derived sources compare the public seq and payload in emission order
and the host position where the output became final.

## Migration inventory

Use `rg -il 'avenger\.(new_)?events\b' -g '*.{rs,sql,md,qmd}'` to refresh.
The initial survey found 53 files in nine trees. The SQL analyzer, language
service and streaming crate describe the diagnostic and fallback paths.
`avenger check --events` and the project `events_census` baseline cover
the example queries and standard library calls in Quarto. The CLI, graph,
results viewer and chart app also capture or inspect events. Include Rust
strings and embedded SQL when moving consumers. Leave unrelated `show query`
and table inspection alone.

The annotation brush, frame-zero timer, pager and playback tests use real
input. Two known failures at the baseline were stale hover on leaving a
grouped slider and a tick visible one frame late. The slider trace exercises
the underlying hit sequence independently of those application results.
On the original 32-control release probe (2bc66f863), median wheel and
move times were 3.96 and 16.48 ms with history, 18.31 and 19.79 ms with
five unread queries per control. These are observations for comparison
with the integrated benchmark, not test thresholds.
