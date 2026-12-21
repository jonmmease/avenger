# Kiln

Fit falling ceramic tiles into a 10 × 20 board. Fill a horizontal row to clear it. Every surviving row drops by the number of cleared rows beneath it, so a gap between two surviving rows stays open.

From the repository root, run

```sh
avenger view examples/falling-blocks/game.av.sql
```

Click the board or use Tab to focus the game, then press Enter. Tab leaves the game.

| Key | Action |
| --- | --- |
| Enter | Start, or play a fresh round after game over |
| Left or Right | Move one column |
| Up | Turn clockwise |
| Down | Move one row |
| Space | Drop to the first obstacle and lock immediately |

Tap once per action. In the native viewer, holding Space can send repeated drops. A turn tries the current position, then one column left, then one right. If all three positions are blocked, the piece stays put. A vertical bar against a wall may need to move inward before it can turn. Gravity moves a piece down one row every 800 ms. When it comes to rest, you have 300 ms to adjust it. Sliding along the floor keeps that deadline. Moving off a ledge cancels it.

Each bag contains one each of I, J, L, O, S, T and Z in random order. **Next** shows the piece that will enter after the current one locks. Each piece starts fully visible at the top of the board. Clearing one, two, three or four rows in one lock earns 100, 300, 600 or 1,000 points. A round ends if the next piece cannot enter or a settled tile remains above the visible board after the rows drop.

## How a turn works

[The script](game.av.sql) stores one row in `round_state`. The board array holds settled cells. The active piece has a kind, a rotation and a position. The game uses the same offsets in `shapes` for collision tests, drawing and the preview. The `tiles` aggregate draws the board, preview and color samples on the start card.

The input `SET` reads `avenger.new_events` even between rounds. It tracks held keys and queues up to five taps in order. Every 50 ms during play, the query reads `avenger.previous.round_state` and plays one action, leaving up to four pending. A lock consumes the whole queue so leftover moves cannot move the next piece. The scheduled query stops after game over.

The `initial` query builds a new round or returns the previous row. During play, the final `CASE` picks one of three results. A move keeps the new pose. A lock that ends the game keeps the scored board and final preview. Otherwise the next piece enters. Each `REPLACE_FIELDS` call names just the fields that change.

A complete row contains ten distinct tiles and exactly one at column zero. A running sum counts those column-zero tiles from the floor up. Adding that count to each surviving tile's row number moves it down. The query checks the next spawn against these new positions before publishing the board and score.

## Try a replay

Run this from the repository root. The first query shows the preview. The second shows that piece in play. The order changes with each game.

```sh
avenger interact examples/falling-blocks/game.av.sql --script - <<'EOF'
key Tab
key Enter
wait 100ms
show query FROM status
key ArrowLeft
key ArrowUp
wait 150ms
key Space
wait 100ms
show query FROM round_state |> SELECT kind, score, lines
show query FROM settled |> ORDER BY y, x
EOF
```
