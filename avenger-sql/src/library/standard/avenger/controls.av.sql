MODULE avenger.controls OPTIONS (description = 'Interactive controls that draw in `controls => [...]` or beside a chart, such as playback scrubbers.');

CREATE PUBLIC COMPONENT playback(
  INOUT v FLOAT64
    OPTIONS (description = 'The current value on the timeline. Starts from the caller variable `DEFAULT`, or the start of the domain when `NULL`.'),
  col FLOAT64
    OPTIONS (description = 'The column whose extent fits the timeline domain when `domain` is omitted.'),
  step FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'The increment of each playback frame, step button, and arrow key. If `NULL`, divides the domain into 100 steps.'),
  domain ARRAY<FLOAT64> DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Explicit `[low, high]` bounds of the timeline. If `NULL`, fits to `MIN(col)` and `MAX(col)`.'),
  every INT64 DEFAULT 250 NOT AGGREGATE
    OPTIONS (description = 'Milliseconds between frames while playing.'),
  loop BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Whether playback wraps to the start after the end. When `FALSE`, playback pauses at the end and Play restarts from the start.'),
  title STRING DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'The label shown above the timeline.'),
  readout BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Whether to show the formatted current value.'),
  width FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Fixed width of the control in pixels. When `NULL`, spans its host plot up to `max_width` (or CSS `max-width`, 480 px by default).'),
  max_width FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Maximum width of the control in pixels when `width` is `NULL`. Defaults to CSS `max-width` on `plot[role=playback]` (480 px).')
)
OPTIONS (
  orient = 'bottom',
  focusable = TRUE,
  focus_ring = FALSE,
  description = 'Draws a play/pause, step, and timeline scrubber control that animates a numeric variable.'
)
BEGIN
  DECLARE playing BOOL DEFAULT FALSE;
  DECLARE tick INT64 DEFAULT 0;
  DECLARE dragging BOOL DEFAULT FALSE;
  DECLARE hovered STRING DEFAULT '';
  DECLARE ring BOOL DEFAULT FALSE;

  SET (v, playing, dragging) = (
    FROM one_row
    |> WITH RECURSIVE
      gestures AS (
        FROM avenger.events AS e
        |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel', 'click', 'key_press')
          OR (type = 'set' AND variable = 'tick')
        |> EXTEND
          IFNULL(domain[SAFE_OFFSET(0)], e.domain.track.x[SAFE_OFFSET(0)]) AS low,
          IFNULL(domain[SAFE_OFFSET(1)], e.domain.track.x[SAFE_OFFSET(1)]) AS high
        |> MATCH_RECOGNIZE(
          ORDER BY seq
          MEASURES
            MIN(seq) AS began,
            COUNT(press.seq) AS presses,
            COUNT(abort.seq) + COUNT(esc.seq) AS cancels,
            COUNT(release.seq) + COUNT(other_down.seq) AS releases,
            COALESCE(LAST(move.inverted.track.x), ANY_VALUE(press.inverted.track.x)) AS pointed,
            ANY_VALUE(toggle.seq) IS NOT NULL AS toggled,
            ANY_VALUE(step_click.mark_id) AS clicked_step,
            ANY_VALUE(key_step.key) AS pressed_key,
            COUNT(timer.seq) AS ticks,
            MAX(low) AS low,
            MAX(high) AS high
          PATTERN (
            press (move | other)* (abort | esc (move | other)* release? | release | other_down)?
            | toggle
            | step_click
            | key_step
            | timer
          )
          DEFINE
            press AS type = 'mouse_down' AND button = 'left'
              AND mark_id IN ('track', 'fill', 'thumb'),
            move AS type = 'cursor_moved',
            release AS type = 'mouse_up',
            abort AS type = 'mouse_cancel',
            other_down AS type = 'mouse_down' AND NOT IFNULL(
              button = 'left' AND mark_id IN ('track', 'fill', 'thumb'),
              FALSE
            ),
            esc AS type = 'key_press' AND key = 'Escape',
            other AS type = 'key_press' AND IFNULL(key != 'Escape', TRUE),
            toggle AS (type = 'click' AND button = 'left' AND mark_id = 'play')
              OR (type = 'key_press' AND key = 'Space'),
            step_click AS type = 'click' AND button = 'left' AND mark_id IN ('prev', 'next'),
            key_step AS type = 'key_press' AND key IN (
              'ArrowRight', 'ArrowUp', 'ArrowLeft', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End'
            ),
            timer AS type = 'set' AND variable = 'tick'
        )
        |> EXTEND MAX(began) OVER () AS latest
        |> WHERE (presses > 0 AND cancels = 0)
          OR toggled
          OR clicked_step IS NOT NULL
          OR pressed_key IS NOT NULL
          OR ticks > 0
      ),
      bounds AS (
        FROM gestures
        |> WHERE low IS NOT NULL
        |> ORDER BY began DESC
        |> LIMIT 1
        |> SELECT low, high
      ),
      -- A drag on the track sets the position directly and pauses playback, resetting the walk.
      anchor AS (
        FROM gestures
        |> WHERE presses > 0
        |> ORDER BY began DESC
        |> LIMIT 1
        |> SELECT
          began,
          pointed,
          releases = 0 AND began = latest AS holds
      ),
      -- Classify every action after the latest drag and collapse consecutive runs of ticks or
      -- same-direction steps so long playback stays well within the recursion limit.
      raw_actions AS (
        FROM gestures
        |> WHERE presses = 0 AND began > IFNULL((FROM anchor |> SELECT began), 0)
        |> SELECT
          began,
          CASE
            WHEN toggled THEN 'toggle'
            WHEN pressed_key = 'Home' THEN 'home'
            WHEN pressed_key = 'End' THEN 'end'
            WHEN ticks > 0 THEN 'tick'
            ELSE 'step'
          END AS kind,
          CASE
            WHEN ticks > 0 THEN 1
            WHEN clicked_step = 'next' THEN 1
            WHEN clicked_step = 'prev' THEN -1
            WHEN pressed_key = 'PageUp' THEN 10
            WHEN pressed_key = 'PageDown' THEN -10
            WHEN pressed_key IN ('ArrowRight', 'ArrowUp') THEN 1
            WHEN pressed_key IN ('ArrowLeft', 'ArrowDown') THEN -1
            ELSE 0
          END AS delta
      ),
      runs AS (
        FROM raw_actions
        |> EXTEND
          CASE
            WHEN kind IN ('toggle', 'home', 'end') THEN TRUE
            WHEN kind != LAG(kind) OVER (ORDER BY began) THEN TRUE
            WHEN kind = 'step' AND SIGN(delta) != SIGN(LAG(delta) OVER (ORDER BY began)) THEN TRUE
            WHEN LAG(kind) OVER (ORDER BY began) IS NULL THEN TRUE
            ELSE FALSE
          END AS starts
        |> EXTEND SUM(IF(starts, 1, 0)) OVER (ORDER BY began) AS n
        |> AGGREGATE ANY_VALUE(kind) AS kind, SUM(delta) AS delta GROUP BY n
      ),
      start AS (
        FROM one_row
        |> LEFT JOIN bounds ON TRUE
        |> LEFT JOIN anchor ON TRUE
        |> EXTEND
          IFNULL(step > 0, FALSE) AS stepped,
          IF(IFNULL(step > 0, FALSE), step, IF(high > low, (high - low) / 100.0, 1.0)) AS unit,
          COALESCE(pointed, v, low) AS x0,
          anchor.began IS NOT NULL OR (FROM runs |> AGGREGATE COUNT(*)) > 0 AS moved,
          IFNULL(holds, FALSE) AS held
        |> EXTEND
          FLOOR(GREATEST(0.0, high - low) / unit) AS whole,
          GREATEST(low, LEAST(high, x0)) AS clamped
        |> EXTEND
          IF(stepped, whole + IF(low + whole * unit < high - unit * 1e-9, 1.0, 0.0), 100.0) AS last,
          low + FLOOR((clamped - low) / unit) * unit AS lower
        |> EXTEND IF(
          stepped AND clamped - lower >= LEAST(lower + unit, high) - clamped,
          LEAST(lower + unit, high),
          IF(stepped, lower, clamped)) AS snapped
        |> EXTEND IF(
          stepped AND snapped >= high,
          last,
          IF(stepped, ROUND((snapped - low) / unit), IF(unit > 0, (snapped - low) / unit, 0.0))) AS p0
      ),
      walk AS (
        FROM start
        |> SELECT 0 AS n, p0 AS p, FALSE AS active
        |> UNION ALL (
          FROM walk
          |> JOIN runs ON runs.n = walk.n + 1
          |> CROSS JOIN start
          |> EXTEND
            IF(walk.active, walk.p + runs.delta, walk.p) AS tick_raw,
            ROUND(walk.p) + runs.delta AS step_raw
          |> SELECT
            walk.n + 1 AS n,
            CASE runs.kind
              WHEN 'home' THEN 0.0
              WHEN 'end' THEN start.last
              WHEN 'toggle' THEN IF(NOT walk.active AND NOT loop AND walk.p >= start.last - 1e-9, 0.0, walk.p)
              WHEN 'tick' THEN CASE
                WHEN NOT walk.active THEN walk.p
                WHEN start.last <= 0 THEN 0.0
                WHEN loop THEN
                  (ROUND(walk.p) + runs.delta)
                    - FLOOR((ROUND(walk.p) + runs.delta) / (start.last + 1.0)) * (start.last + 1.0)
                ELSE LEAST(start.last, tick_raw)
              END
              ELSE CASE
                WHEN start.last <= 0 THEN 0.0
                WHEN loop THEN
                  step_raw - FLOOR(step_raw / (start.last + 1.0)) * (start.last + 1.0)
                ELSE GREATEST(0.0, LEAST(start.last, walk.p + runs.delta))
              END
            END AS p,
            CASE runs.kind
              WHEN 'toggle' THEN NOT walk.active
              WHEN 'end' THEN IF(loop, walk.active, FALSE)
              WHEN 'tick' THEN IF(walk.active AND NOT loop AND tick_raw >= start.last - 1e-9, FALSE, walk.active)
              ELSE walk.active
            END AS active
        )
      )
    |> CROSS JOIN start
    |> CROSS JOIN (FROM walk |> ORDER BY n DESC |> LIMIT 1 |> SELECT p, active)
    |> SELECT AS STRUCT
      CASE
        WHEN NOT moved THEN v
        WHEN low IS NULL THEN x0
        WHEN high <= low THEN low
        WHEN stepped AND p > whole THEN high
        ELSE low + p * unit
      END,
      active,
      held
  );

  SET tick = tick + 1 OPTIONS (every = every, enabled = playing, events = TRUE);

  SET hovered = IFNULL((
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'cursor_left')
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT IF(type = 'cursor_moved', IFNULL(mark_id, ''), '')
  ), '');

  SET ring = IFNULL((
    FROM avenger.events
    |> WHERE type IN ('focus', 'blur', 'key_press', 'mouse_down')
    |> AGGREGATE
      MAX(IF(type = 'focus', seq, NULL)) AS focused_at,
      MAX(IF(type = 'blur', seq, NULL)) AS blurred_at,
      MAX(IF(type = 'focus' AND key = 'Tab', seq, NULL)) AS tabbed_at,
      MAX(IF(type = 'key_press' AND key NOT IN ('Alt', 'CapsLock', 'Control', 'Shift', 'Super'), seq, NULL)) AS pressed_at,
      MAX(IF(type = 'mouse_down', seq, NULL)) AS downed_at
    |> SELECT focused_at > IFNULL(blurred_at, 0)
      AND GREATEST(IF(tabbed_at = focused_at, focused_at, 0), IFNULL(pressed_at, 0)) > IFNULL(downed_at, 0)
  ), FALSE);

  FROM GROUP ROWS
  |> AGGREGATE MIN(col) AS lo, MAX(col) AS hi
  |> EXTEND
    IFNULL(domain[SAFE_OFFSET(0)], lo) AS low,
    IFNULL(domain[SAFE_OFFSET(1)], hi) AS high
  |> EXTEND
    GREATEST(low, LEAST(high, IFNULL(v, low))) AS thumb_at,
    IFNULL(step, IF(high > low, (high - low) / 100.0, 1.0)) AS unit,
    title IS NOT NULL OR readout AS has_header
  |> EXTEND
    IF(has_header, 0.56, 0.72) AS rail,
    IF(has_header, 0.04, 0.06) AS btn_y0,
    IF(has_header, 0.36, 0.44) AS btn_y1,
    IF(has_header, 0.20, 0.25) AS btn_yc,
    LEAST(1.0, 320.0 / GREATEST(COALESCE(width, max_width, 480.0), 160.0)) AS bw,
    CASE WHEN dragging THEN 0.16 WHEN hovered = 'thumb' THEN 0.08 ELSE 0.0 END AS thumb_state_opacity,
    IF(hovered = 'prev', 0.10, 0.0) AS prev_state_opacity,
    IF(NOT playing AND hovered = 'play', 0.10, 0.0) AS play_state_opacity,
    IF(hovered = 'next', 0.10, 0.0) AS next_state_opacity,
    IF(playing, 0.0, 1.0) AS play_icon_opacity,
    IF(playing, 1.0, 0.0) AS pause_icon_opacity,
    IF(ring, 1.0, 0.0) AS ring_opacity,
    IF(readout, FORMAT('%.*f', CASE
      WHEN ABS(unit - ROUND(unit)) < 1e-9 THEN 0
      WHEN ABS(unit * 10 - ROUND(unit * 10)) < 1e-9 THEN 1
      WHEN ABS(unit * 100 - ROUND(unit * 100)) < 1e-9 THEN 2
      ELSE 3 END, thumb_at), '') AS readout_text
  |> AGGREGATE layer(
    mark_symbol(
      x => x(low, scale => scale(zero => FALSE, nice => FALSE)),
      y => value(rail),
      size => 400,
      opacity => 0,
      interactive => FALSE,
      id => 'start',
    ),
    mark_symbol(
      x => high,
      y => value(rail),
      size => 400,
      opacity => 0,
      interactive => FALSE,
      id => 'end',
    ),
    mark_rule(
      x => low,
      x2 => high,
      y => value(rail),
      stroke_width => 4,
      id => 'track',
      role => 'track',
    ),
    mark_rule(
      x => low,
      x2 => thumb_at,
      y => value(rail),
      stroke_width => 4,
      id => 'fill',
      role => 'fill',
    ),
    mark_symbol(
      x => thumb_at,
      y => value(rail),
      size => 400,
      fill_opacity => 0,
      stroke_width => 2,
      opacity => value(ring_opacity),
      interactive => FALSE,
      id => 'ring',
      role => 'ring',
    ),
    mark_symbol(
      x => thumb_at,
      y => value(rail),
      size => 196,
      fill_opacity => 1,
      stroke_width => 1,
      id => 'thumb',
      role => 'thumb',
    ),
    mark_symbol(
      x => thumb_at,
      y => value(rail),
      size => 196,
      fill_opacity => value(thumb_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_rect(
      x => value(0.5 - 0.195 * bw),
      x2 => value(0.5 - 0.085 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      stroke_width => 1,
      id => 'prev',
      role => 'button',
    ),
    mark_rect(
      x => value(0.5 - 0.195 * bw),
      x2 => value(0.5 - 0.085 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      fill_opacity => value(prev_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_rule(
      x => value(0.5 - 0.156 * bw),
      y => value(btn_y0 + 0.075),
      y2 => value(btn_y1 - 0.075),
      stroke_width => 1.8,
      interactive => FALSE,
      role => 'icon_rule',
    ),
    mark_symbol(
      x => value(0.5 - 0.132 * bw),
      y => value(btn_yc),
      shape => 'triangle-left',
      size => 52,
      fill_opacity => 1,
      stroke_width => 0,
      interactive => FALSE,
      role => 'icon',
    ),
    mark_rect(
      x => value(0.5 - 0.065 * bw),
      x2 => value(0.5 + 0.065 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      stroke_width => 1,
      id => 'play',
      role => 'button',
    ),
    mark_rect(
      x => value(0.5 - 0.065 * bw),
      x2 => value(0.5 + 0.065 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      fill_opacity => value(play_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_rect(
      x => value(0.5 - 0.065 * bw),
      x2 => value(0.5 + 0.065 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      opacity => value(pause_icon_opacity),
      stroke_width => 1,
      interactive => FALSE,
      role => 'play_active',
    ),
    mark_symbol(
      x => value(0.5 + 0.004 * bw),
      y => value(btn_yc),
      shape => 'triangle-right',
      size => 80,
      fill_opacity => 1,
      stroke_width => 0,
      opacity => value(play_icon_opacity),
      interactive => FALSE,
      role => 'icon',
    ),
    mark_rule(
      x => value(0.5 - 0.015 * bw),
      y => value(btn_y0 + 0.07),
      y2 => value(btn_y1 - 0.07),
      stroke_width => 2.5,
      opacity => value(pause_icon_opacity),
      interactive => FALSE,
      role => 'pause_icon',
    ),
    mark_rule(
      x => value(0.5 + 0.015 * bw),
      y => value(btn_y0 + 0.07),
      y2 => value(btn_y1 - 0.07),
      stroke_width => 2.5,
      opacity => value(pause_icon_opacity),
      interactive => FALSE,
      role => 'pause_icon',
    ),
    mark_rect(
      x => value(0.5 + 0.085 * bw),
      x2 => value(0.5 + 0.195 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      stroke_width => 1,
      id => 'next',
      role => 'button',
    ),
    mark_rect(
      x => value(0.5 + 0.085 * bw),
      x2 => value(0.5 + 0.195 * bw),
      y => value(btn_y0),
      y2 => value(btn_y1),
      fill_opacity => value(next_state_opacity),
      stroke_width => 0,
      interactive => FALSE,
      role => 'state',
    ),
    mark_symbol(
      x => value(0.5 + 0.132 * bw),
      y => value(btn_yc),
      shape => 'triangle-right',
      size => 52,
      fill_opacity => 1,
      stroke_width => 0,
      interactive => FALSE,
      role => 'icon',
    ),
    mark_rule(
      x => value(0.5 + 0.156 * bw),
      y => value(btn_y0 + 0.075),
      y2 => value(btn_y1 - 0.075),
      stroke_width => 1.8,
      interactive => FALSE,
      role => 'icon_rule',
    ),
    mark_text(
      text => IFNULL(title, ''),
      x => value(0),
      y => value(1),
      align => 'left',
      baseline => 'top',
      size => 13,
      interactive => FALSE,
      id => 'title',
    ),
    mark_text(
      text => readout_text,
      x => value(1),
      y => value(1),
      align => 'right',
      baseline => 'top',
      size => 13,
      interactive => FALSE,
      id => 'readout',
    ),
    role => 'playback',
    width => width,
    max_width => max_width,
    height => IF(title IS NULL AND NOT readout, 48, 64),
  ) AS chart;
END;

-- IMPORT MODULE avenger.controls.fps;
-- FROM one_row |> SELECT fps() AS chart
CREATE PUBLIC COMPONENT fps()
OPTIONS (description = 'Shows the script update rate over at least half a second. Counts scheduled frame updates, not displayed frames. Keeps an otherwise idle view ticking.')
BEGIN
  DECLARE started INT64;
  DECLARE updates INT64 DEFAULT 0;
  DECLARE rate INT64;

  SET (started, updates, rate) = (
    FROM one_row
    |> EXTEND UNIX_MICROS(CURRENT_TIMESTAMP()) AS now_us
    |> EXTEND now_us - started AS elapsed
    |> EXTEND elapsed IS NULL OR elapsed < 0 AS restart
    |> SELECT AS STRUCT
         IF(restart OR elapsed >= 500000, now_us, started),
         IF(restart OR elapsed >= 500000, 0, updates + 1),
         CASE
           WHEN restart THEN NULL
           WHEN elapsed >= 500000 THEN CAST(ROUND((updates + 1) * 1000000.0 / elapsed) AS INT64)
           ELSE rate
         END
  ) OPTIONS (every = 'frame', events = FALSE);

  FROM one_row
  |> SELECT text_box(
       CONCAT(IFNULL(CAST(rate AS STRING), '—'), ' FPS'),
       role => 'fps', text_align => 'end', measure_over => ['888 FPS']
     ) AS chart;
END;
