# Drift

Fly through a field of spinning rocks. From the repository root, run

```sh
avenger view examples/drift/game.av.sql
```

Click the playfield or press Tab to focus it. Press Enter, then tap Space to split the rock directly ahead.

| Control | Action |
| --- | --- |
| Left / Right | Turn the ship. Hold both to stop turning. |
| Up | Thrust along the nose. Release to coast. |
| Space or **Fire** | Send a pulse from the nose. Wait 180 ms between shots. |
| Tab | Leave the field to pause. Click the field to resume. |
| Enter | Start a flight or restart after a collision. |

The ship keeps moving when you turn. To slow down, turn against the drift and thrust. A pulse inherits the ship's velocity, so it can travel sideways too. Tap once per shot. Holding Space can repeat on some hosts.

Large rocks split into two medium rocks for 10 points. Each medium rock splits into two small rocks for 25 points. Each small rock disappears for 50 points. Clear the first four rocks and all their fragments for 1,040 points. Each new wave adds one large rock, up to eight. The score carries over. One collision ends the flight.

## How a frame works

In [the script](game.av.sql), the input `SET` reads `avenger.new_events` and remembers held keys and short taps. The scheduled `flight` table uses elapsed time to propose a turn and a displacement. The first frame after focus returns takes no time. A slow frame advances at most 1/15 of a second.

The `contacts` table checks the entire path of each pulse and the ship against each moving rock, including across the field edges. Each pulse stops at its first contact with a rock present at the start of the frame. The `hits` view groups contacts by rock so two pulses cannot score the same rock twice. A pulse wins a tie with the ship. An earlier ship collision stops the frame at impact.

The `ship`, `rocks` and `pulses` tables use the same results. The `sprites` view duplicates objects at the edges for drawing only. One ordered canvas path mark draws the moving objects from the shapes in `artwork`.

## Replay the opening

Run this from the repository root. The first pulse scores 10 points. The last two queries show the ship moving with the same velocity after you release the keys.

```sh
avenger interact examples/drift/game.av.sql --fps 60 --script - <<'EOF'
key Tab
key Enter
key Space
wait 20f
show query FROM ship |> SELECT score, wave
show query FROM rocks |> SELECT tier, id |> ORDER BY id
keydown ArrowRight; keydown ArrowUp
wait 20f
keyup ArrowRight; keyup ArrowUp
show query FROM ship |> SELECT x, y, vx, vy, heading
wait 15f
show query FROM ship |> SELECT x, y, vx, vy, heading
EOF
```
