# avenger-datafusion-recursive

Recursive queries for Apache DataFusion, with the depth of each row, its bounds, and a limit of iterations. DataFusion's own recursive query has no depth and no limit, and its work table cannot be made outside its crate, so this crate has a node, a work table, and an executor of its own.

`recursive(name, base, term, distinct, depth)` makes a `RecursiveNode`. The term reads the rows of the iteration before it through a scan of `work_table(name, data)`, where `data` is the schema that `data_schema(&base)` gives: the names and the types of the columns of the base, each column nullable. The base gives the rows of the iteration 0, and each later iteration runs the term over the rows that the iteration before it gave, until an iteration gives no row. With `distinct`, a row that the result already holds is left out, so it does not go to the next iteration either.

A `Depth` adds a column of the number of the iteration of each row, after the columns of the base. The term does not see the column, and `distinct` does not compare it. Its upper bound is the last iteration that runs, and its lower bound is the first iteration whose rows go out. The rows of the iterations before the lower bound still go to the next iteration.

A recursion runs at most `ITERATION_LIMIT`, 500, iterations after its base. It runs one more to tell whether it ends there, and a row of that iteration ends the query with an error.

The node blocks the pushdown of a filter into its inputs, since a filter of the rows that go out is not a filter of the rows that go to the next iteration. A query planner plans the node with `RecursiveExtensionPlanner`, as a `RecursiveExec`, which runs one partition and starts no task. Before each iteration, the first one too, the executor resets the term with DataFusion's `reset_plan_states`, so a node with state, such as a join, starts again. Each run binds the scans of its name in its term to its own rows, so a recursion of the same name inside a term reads its own rows, and its base reads the rows of the recursion around it.
