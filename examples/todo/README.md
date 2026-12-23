# Edit a task in place

From the repository root, run the example with the native viewer.

```sh
avenger view examples/todo/todo.av.sql
```

1. Double-click either **Buy milk**. When the text is selected, type **Buy eggs** and press Enter. Only that task changes.
2. Open the other task. Type a replacement and press Escape to discard it. Tab or clicking away keeps an unfinished draft. Finish or cancel it before opening another task.
3. Click the circle to toggle completion or the × to remove a task. Both work while editing. Removing the active task discards its draft.
4. Type in **Add a task** and press Enter. The field clears. Try the same title twice or remove all the tasks and add another.

Whitespace-only input leaves the list unchanged. Changes last for this session. Keep enough height in the window to see the list as it grows.

## Replay the example

```sh
cd examples/todo
avenger interact todo.av.sql --size 314x102 --script edit.txt
```

The [script](edit.txt) renames and completes the first task, then checks both titles by querying the table. The second task keeps its original title. For a longer list allow 32 more pixels per row.

## How the rows work

[The query](todo.av.sql) keeps the tasks in a table that updates on input. The table starts with two rows because `avenger.previous.started` is false. Later in the same update, `SET started = TRUE` prevents the rows from returning after deletion. Reading the previous value never requests a frame. The hit areas carry a stable `task_id`, so equal labels and changes in position are harmless. The center of the active row swaps a label for one submit-mode `text_input`. Both use the same track and [type size](styles/main.css).

`initial_text` shows the task description in submit mode in place of `value`, without writing the submit target. Escape reverts to it. `autofocus` selects it when the editor appears if the chart still has keyboard focus and the add field is unfocused. `tasks` and `editing` compare the count with the same `avenger.previous.seen` before `SET seen = submissions` records it. The count tells the table to save the text even when the user submitted an identical string. Several submissions in one update expose only the last string. The add field has a separate variable and count.
