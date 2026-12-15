-- Drift. Record key transitions even between frames and while the game is paused.
DECLARE focus_seq INT64 DEFAULT 0;
DECLARE request INT64 DEFAULT 0;
DECLARE fire_seq INT64 DEFAULT 0;
DECLARE held ARRAY<STRING> DEFAULT [];
DECLARE taps ARRAY<STRUCT<k STRING, seq INT64>> DEFAULT [];
DECLARE running BOOL DEFAULT FALSE;
DECLARE checked_seq INT64 DEFAULT 0;

SET (focus_seq, request, fire_seq, held, taps) = (
    FROM one_row
    |> WITH
        events AS (
            FROM avenger.new_events
            |> WHERE focused = 'game' OR mark_id = 'game'
        ),
        keys AS (
            FROM UNNEST(avenger.previous.held) AS k
            |> SELECT k, 0 AS seq, TRUE AS down
            |> UNION ALL (
                FROM events
                |> WHERE (focused = 'game' AND type IN ('key_press', 'key_release'))
                    OR type = 'blur'
                |> CROSS JOIN UNNEST(['Enter', 'Space', 'ArrowUp', 'ArrowLeft', 'ArrowRight']) AS k
                |> WHERE key = k OR type = 'blur'
                |> SELECT k, seq, type = 'key_press' AS down
               )
            |> EXTEND
                lag(down) OVER (PARTITION BY k ORDER BY seq) AS was_down,
                row_number() OVER (PARTITION BY k ORDER BY seq DESC) AS recency,
        ),
        presses AS (
            FROM keys
            |> WHERE seq > 0 AND down AND NOT ifnull(was_down, FALSE)
            |> SELECT k, seq
            |> UNION ALL (
                FROM events
                |> WHERE type = 'click'
                    AND mark_id = 'game'
                    AND mark_role = 'fire'
                    AND button = 'left'
                |> SELECT 'Space' AS k, seq
               )
        ),
    |> CROSS JOIN events
    |> AGGREGATE max(seq WHERE type = 'focus') AS gained, max(seq WHERE type = 'blur') AS lost
    |> EXTEND if(
        ifnull(lost, 0) > ifnull(gained, 0),
        0,
        ifnull(gained, avenger.previous.focus_seq),
       ) AS current_focus
    |> CROSS JOIN (
        FROM presses
        |> AGGREGATE max(seq WHERE k = 'Enter') AS start_key, max(seq WHERE k = 'Space') AS fire_key
       )
    |> LEFT JOIN avenger.previous.ship ON TRUE
    |> SELECT AS STRUCT
        current_focus,
        if(
            ifnull(alive, FALSE) OR current_focus = 0,
            avenger.previous.request,
            ifnull(start_key, avenger.previous.request),
        ),
        ifnull(fire_key, avenger.previous.fire_seq),
        ARRAY(
            FROM keys
            |> WHERE down AND recency = 1
            |> SELECT k
            |> ORDER BY k
        ),
        ARRAY(
            FROM presses
            |> WHERE k LIKE 'Arrow%'
            |> UNION ALL (
                FROM UNNEST(avenger.previous.taps) AS t
                |> SELECT t.k, t.seq
               )
            |> AGGREGATE max(seq) AS last_seq GROUP BY k
            |> ORDER BY k
            |> SELECT AS STRUCT k, last_seq AS seq
        ),
);

-- Once paused or finished, wake the clock only on focus or a new start request.
SET (running, checked_seq) = (
    FROM one_row
    |> LEFT JOIN avenger.previous.ship ON TRUE
    |> SELECT AS STRUCT
        focus_seq > 0 AND request > 0 AND (ifnull(alive, FALSE) OR request > ifnull(round_id, 0)),
        greatest(focus_seq, request),
) OPTIONS (
    every = 'frame',
    immediate = TRUE,
    enabled = running OR greatest(focus_seq, request) > checked_seq,
);

CREATE FUNCTION wrap(v FLOAT64, span FLOAT64) AS (v - span * floor(v / span));
CREATE FUNCTION delta(v FLOAT64, span FLOAT64) AS (wrap(v + span / 2, span) - span / 2);
CREATE FUNCTION sq(v FLOAT64) AS (v * v);
CREATE FUNCTION speed_factor(vx FLOAT64, vy FLOAT64, cap FLOAT64) AS (cap
    / greatest(cap, sqrt(sq(vx) + sq(vy))));
CREATE FUNCTION radius(tier INT64) AS (CASE tier WHEN 3 THEN 42.0 WHEN 2 THEN 25.0 ELSE 14.0 END);
CREATE FUNCTION points(tier INT64) AS (CASE tier WHEN 3 THEN 10 WHEN 2 THEN 25 ELSE 50 END);

-- Flight proposes a segment. Turning changes the nose independently of velocity.
CREATE TABLE flight (
    fresh BOOL,
    stamp INT64,
    dt FLOAT64,
    age FLOAT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    dx FLOAT64,
    dy FLOAT64,
    heading FLOAT64,
    turn FLOAT64,
    thrust BOOL,
    firing BOOL,
    ready_at FLOAT64,
    last_tap INT64,
)
OPTIONS (every = 'frame', enabled = running) AS (
    FROM one_row
    |> LEFT JOIN avenger.previous.ship AS s ON TRUE
    |> CROSS JOIN (
        FROM UNNEST(taps) AS t
        |> AGGREGATE
            max(t.seq WHERE t.k = 'ArrowUp') AS up_seq,
            max(t.seq WHERE t.k = 'ArrowLeft') AS left_seq,
            max(t.seq WHERE t.k = 'ArrowRight') AS right_seq,
            ifnull(max(t.seq), 0) AS newest,
       )
    |> EXTEND
        unix_micros(current_timestamp()) AS now_us,
        NOT ifnull(alive, FALSE) AS fresh,
        greatest(ifnull(last_tap, 0), request, focus_seq) AS cutoff,
    |> EXTEND
        if(
            fresh OR focus_seq != focus_id,
            0.0,
            least(1.0 / 15, greatest(0.0, (now_us - stamp) / 1000000.0)),
        ) AS dt,
        if(fresh, 0.0, age) AS elapsed,
        if(fresh, 0.0, ready_at) AS cooldown,
        if(fresh, 0.0, vx) AS ux,
        if(fresh, 0.0, vy) AS uy,
        if(fresh, -pi() / 2, heading) AS angle0,
        'ArrowUp' IN UNNEST(held) OR ifnull(up_seq > cutoff, FALSE) AS pushing,
        'ArrowLeft' IN UNNEST(held) OR ifnull(left_seq > cutoff, FALSE) AS ccw,
        'ArrowRight' IN UNNEST(held) OR ifnull(right_seq > cutoff, FALSE) AS cw,
    |> EXTEND (if(cw, 1, 0) - if(ccw, 1, 0)) * dt * 210 * pi() / 180 AS turn
    |> EXTEND
        ux + if(pushing, 200 * dt * cos(angle0 + turn / 2), 0.0) AS wx,
        uy + if(pushing, 200 * dt * sin(angle0 + turn / 2), 0.0) AS wy,
    |> EXTEND if(pushing, speed_factor(wx, wy, 320), 1.0) AS ratio
    |> SELECT
        fresh,
        now_us,
        dt,
        elapsed,
        if(fresh, 480.0, x),
        if(fresh, 300.0, y),
        wx * ratio,
        wy * ratio,
        (ux + wx * ratio) * dt / 2,
        (uy + wy * ratio) * dt / 2,
        angle0,
        turn,
        pushing,
        fire_seq > greatest(ifnull(fired, 0), request, focus_seq) AND elapsed + dt >= cooldown,
        cooldown,
        if(dt = 0, cutoff, newest),
);

-- Earliest contact along one relative displacement, expressed as a fraction of this frame.
CREATE FUNCTION entry_time(a FLOAT64, b FLOAT64, c FLOAT64) AS (CASE
    WHEN c <= 0 THEN 0.0
    WHEN a > 0 AND b < 0 AND sq(b) >= a * c THEN c / (-b + sqrt(greatest(0.0, sq(b) - a * c)))
END);

-- Object zero is the ship. Each pulse stops at its first rock.
CREATE TABLE contacts (object_id INT64, rock_id INT64, tier INT64, hit_at FLOAT64)
OPTIONS (every = 'frame', enabled = running) AS (
    FROM avenger.previous.rocks AS r
    |> CROSS JOIN flight AS f
    |> CROSS JOIN (
        FROM flight
        |> SELECT
            0 AS object_id,
            x AS px,
            y AS py,
            dx AS sx,
            dy AS sy,
            11.0 AS reach,
            1.0 AS until_t,
        |> UNION ALL (
            FROM avenger.previous.pulses AS p
            |> CROSS JOIN flight
            |> SELECT
                p.id,
                p.x,
                p.y,
                p.vx * dt,
                p.vy * dt,
                3.0,
                if(dt > 0, least(1.0, p.ttl / dt), 1.0),
           )
       )
    |> WHERE NOT fresh
    |> EXTEND
        delta(px - r.x, 960) AS rx,
        delta(py - r.y, 600) AS ry,
        sx - r.vx * f.dt AS ux,
        sy - r.vy * f.dt AS uy,
    |> EXTEND entry_time(
        sq(ux) + sq(uy),
        rx * ux + ry * uy,
        sq(rx) + sq(ry) - sq(radius(r.tier) + reach),
       ) AS hit_at
    |> WHERE hit_at <= until_t
    |> EXTEND row_number() OVER (PARTITION BY object_id ORDER BY hit_at, r.id) AS priority
    |> WHERE object_id = 0 OR priority = 1
    |> SELECT object_id, r.id, r.tier, hit_at
);

-- All pulses that strike the same rock in this step stop there. Score it once. A pulse wins an exact tie with the ship.
CREATE VIEW hits AS (
    FROM contacts
    |> AGGREGATE
        min(hit_at WHERE object_id != 0) AS at_pulse,
        min(hit_at WHERE object_id = 0) AS at_ship,
       GROUP BY rock_id, tier
);

CREATE TABLE ship (
    round_id INT64,
    alive BOOL,
    focus_id INT64,
    stamp INT64,
    age FLOAT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    heading FLOAT64,
    thrust BOOL,
    fired INT64,
    ready_at FLOAT64,
    last_tap INT64,
    score INT64,
    wave INT64,
    new_wave BOOL,
    stop_at FLOAT64,
)
OPTIONS (every = 'frame', enabled = running) AS (
    FROM hits
    |> EXTEND min(if(at_pulse IS NULL OR at_ship < at_pulse, at_ship, NULL)) OVER () AS crash
    |> AGGREGATE
        min(crash) AS impact,
        ifnull(sum(points(tier) WHERE at_pulse <= ifnull(crash, 1.0)), 0) AS earned,
        countif(tier = 1 AND at_pulse IS NOT NULL) AS gone,
    |> CROSS JOIN (
        FROM avenger.previous.rocks
        |> AGGREGATE count(*) AS total
       )
    |> CROSS JOIN flight AS f
    |> LEFT JOIN avenger.previous.ship AS old ON TRUE
    |> EXTEND ifnull(impact, 1.0) AS t, NOT fresh AND total = gone AND impact IS NULL AS cleared
    |> SELECT
        request,
        impact IS NULL,
        focus_seq,
        f.stamp,
        f.age + dt * t,
        wrap(f.x + dx * t, 960),
        wrap(f.y + dy * t, 600),
        f.vx,
        f.vy,
        f.heading + turn * t,
        f.thrust,
        fire_seq,
        if(firing, f.age + dt + 0.18, f.ready_at),
        f.last_tap,
        if(fresh, 0, old.score + earned),
        if(fresh, 1, old.wave + if(cleared, 1, 0)),
        fresh OR cleared,
        t,
);

-- Spawn each wave around the current ship, with a clear shot straight ahead on launch.
CREATE VIEW launch AS (
    FROM ship AS s
    |> CROSS JOIN UNNEST(generate_array(0, least(8, s.wave + 3) - 1)) AS i
    |> WHERE new_wave
    |> EXTEND 2 * pi() * i / least(8, s.wave + 3) - pi() / 2 + (wave - 1) * 0.71 AS a
    |> EXTEND
        if(i = 0 AND wave = 1, 0.0, 0.35 + sin(i * 2.4 + wave) * 0.52) AS skew,
        28 + mod(i * 31 + (wave - 1) * 11, 40) AS speed,
    |> SELECT
        wave * 1000 + i * 10 + 1 AS id,
        3 AS tier,
        wrap(s.x + 370 * cos(a), 960) AS x,
        wrap(s.y + 234 * sin(a), 600) AS y,
        -speed * cos(a + skew) AS vx,
        -speed * sin(a + skew) AS vy,
        a * 180 / pi() AS angle,
        if(mod(i, 2) = 0, 17.0, -23.0) AS spin,
);

-- The last digit follows a binary tree. Each root 1 has children 2 and 3, then 4 to 7.
CREATE TABLE rocks (
    id INT64,
    tier INT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    angle FLOAT64,
    spin FLOAT64,
)
OPTIONS (every = 'frame', enabled = running) AS (
    FROM launch
    |> UNION ALL (
        FROM avenger.previous.rocks AS r
        |> CROSS JOIN ship AS s
        |> CROSS JOIN flight AS f
        |> LEFT JOIN hits AS h ON r.id = h.rock_id
        |> WHERE NOT s.new_wave
        |> EXTEND ifnull(h.at_pulse <= s.stop_at, FALSE) AS split
        |> WHERE NOT split OR r.tier > 1
        |> CROSS JOIN UNNEST(if(split, [-1, 1], [0])) AS side
        |> EXTEND
            r.angle * pi() / 180 + 0.45 AS axis,
            if(split, r.tier - 1, r.tier) AS level,
            if(split, h.at_pulse, s.stop_at) * dt AS elapsed,
        |> EXTEND side * cos(axis) AS ux, side * sin(axis) AS uy, dt * s.stop_at - elapsed AS remain
        |> EXTEND r.vx + ux * 48 AS wx, r.vy + uy * 48 AS wy
        |> EXTEND speed_factor(wx, wy, 150) AS ratio
        |> EXTEND radius(r.tier) - radius(level) AS separation
        |> SELECT
            if(split, r.id + mod(r.id, 10) + if(side > 0, 1, 0), r.id),
            level,
            wrap(r.x + r.vx * elapsed + ux * separation + wx * ratio * remain, 960),
            wrap(r.y + r.vy * elapsed + uy * separation + wy * ratio * remain, 600),
            wx * ratio,
            wy * ratio,
            r.angle + dt * s.stop_at * r.spin,
            if(split, side * abs(r.spin) * 1.4, r.spin),
       )
);

CREATE TABLE pulses (id INT64, x FLOAT64, y FLOAT64, vx FLOAT64, vy FLOAT64, ttl FLOAT64)
OPTIONS (every = 'frame', enabled = running) AS (
    FROM avenger.previous.pulses AS p
    |> CROSS JOIN flight AS f
    |> CROSS JOIN ship AS s
    |> LEFT JOIN contacts AS c ON p.id = c.object_id AND c.hit_at <= s.stop_at
    |> EXTEND dt * s.stop_at AS elapsed
    |> WHERE NOT new_wave AND c.object_id IS NULL AND p.ttl > elapsed
    |> SELECT
        p.id,
        wrap(p.x + p.vx * elapsed, 960),
        wrap(p.y + p.vy * elapsed, 600),
        p.vx,
        p.vy,
        p.ttl - elapsed,
    |> UNION ALL (
        FROM ship AS s
        |> CROSS JOIN flight AS f
        |> WHERE alive AND firing
        |> SELECT
            fire_seq,
            wrap(s.x + 22 * cos(s.heading), 960),
            wrap(s.y + 22 * sin(s.heading), 600),
            s.vx + 540 * cos(s.heading),
            s.vy + 540 * sin(s.heading),
            1.15,
       )
);

-- Keep only the last quarter second of fractures. They never enter the contact query.
CREATE TABLE bursts (x FLOAT64, y FLOAT64, age FLOAT64)
OPTIONS (every = 'frame', enabled = running) AS (
    FROM avenger.previous.bursts AS b
    |> CROSS JOIN flight AS f
    |> CROSS JOIN ship AS s
    |> WHERE NOT f.fresh AND b.age + dt * stop_at < 0.25
    |> SELECT b.x, b.y, b.age + dt * stop_at
    |> UNION ALL (
        FROM hits
        |> JOIN avenger.previous.rocks AS r ON rock_id = r.id
        |> CROSS JOIN flight AS f
        |> CROSS JOIN ship AS s
        |> WHERE at_pulse <= stop_at
        |> SELECT
            wrap(r.x + r.vx * dt * at_pulse, 960),
            wrap(r.y + r.vy * dt * at_pulse, 600),
            dt * (stop_at - at_pulse),
       )
);

CREATE VIEW status AS (
    FROM one_row
    |> LEFT JOIN ship ON TRUE
    |> SELECT alive, ifnull(score, 0) AS score, ifnull(wave, 1) AS wave, focus_seq > 0 AS focused
);

CREATE TABLE stars AS (
    FROM UNNEST(generate_array(1, 250)) AS i
    |> SELECT
        i,
        mod(733 * i * i + 11 * i, 961) AS x,
        mod(431 * i + 17 * i * i, 601) AS y,
        if(mod(i, 17) = 0, 7, if(mod(i, 3) = 0, 3, 1)) AS area,
);
-- Positive shapes are rock tiers. The ship, pulses, shards and exhaust use 0 through -3.
-- Edge copies only live in the drawing. One body can appear in four corners.
CREATE VIEW sprites AS (
    FROM rocks
    |> SELECT tier AS shape, id AS rock_id, x, y, angle, radius(tier) + 5 AS extent
    |> UNION ALL (
        FROM ship
        |> SELECT 0, NULL, x, y, heading * 180 / pi(), 40.0
       )
    |> UNION ALL (
        FROM ship
        |> WHERE thrust AND alive
        |> SELECT -3, NULL, x, y, heading * 180 / pi(), 40.0
       )
    |> UNION ALL (
        FROM pulses
        |> SELECT -1, NULL, x, y, atan2(vy, vx) * 180 / pi(), 16.0
       )
    |> UNION ALL (
        FROM bursts
        |> CROSS JOIN UNNEST(generate_array(0, 6)) AS i
        |> EXTEND i * 2 * pi() / 7 + age AS a, 8 + age * 190 AS d
        |> SELECT
            -2,
            NULL,
            wrap(x + d * cos(a), 960),
            wrap(y + d * sin(a), 600),
            a * 180 / pi(),
            8.0,
       )
    |> CROSS JOIN UNNEST(
        CASE WHEN x < extent THEN [0, 960] WHEN x > 960 - extent THEN [0, -960] ELSE [0] END,
       ) AS ax
    |> CROSS JOIN UNNEST(
        CASE WHEN y < extent THEN [0, 600] WHEN y > 600 - extent THEN [0, -600] ELSE [0] END,
       ) AS ay
    |> SELECT shape, rock_id, x + ax AS cx, y + ay AS cy, angle
);

-- One row per layer of artwork, with the nose of the ship pointing right.
CREATE TABLE artwork AS (
    FROM UNNEST(
        [
            STRUCT(
                3 AS shape,
                0 AS z,
                'M-44 -5 L-34 -29 -7 -43 17 -37 39 -19 36 -4 44 11 27 36 4 42 -16 33 -30 31 -41 15 Z' AS outline,
                '#353952' AS paint,
                '#bec8f5' AS edge,
            ),
            (
                3,
                1,
                'M-34 -28 L-8 -41 15 -36 4 -19 -23 -11 Z M36 -4 L42 11 26 34 18 14 Z M-40 14 L-24 5 -15 31 -29 29 Z',
                '#62678b',
                'transparent',
            ),
            (3, 2, 'M-13 -39 L-3 -18 -12 -7 5 11 3 19 M-12 -7 L-23 -3', 'transparent', '#f4ad81'),
            (2, 0, 'M-26 -4 L-14 -21 2 -26 20 -18 26 2 15 21 -3 25 -22 13 Z', '#353952', '#bec8f5'),
            (
                2,
                1,
                'M-23 -4 L-13 -20 1 -23 5 -8 -12 1 Z M24 1 L14 19 3 11 Z',
                '#62678b',
                'transparent',
            ),
            (2, 2, 'M-18 15 L-7 2 1 4 11 -11', 'transparent', '#f4ad81'),
            (1, 0, 'M-15 -2 L-9 -12 6 -14 14 -3 10 10 -2 14 -13 7 Z', '#353952', '#bec8f5'),
            (1, 1, 'M-13 -2 L-8 -10 5 -12 2 -4 Z', '#62678b', 'transparent'),
            (1, 2, 'M-7 9 L-1 1 6 2', 'transparent', '#f4ad81'),
            (-2, 3, 'M-6 0 L2 -2 5 1 Z', '#ffbd81', 'transparent'),
            (-1, 3, 'M-8 0 L-6 -6 0 -8 6 -6 8 0 6 6 0 8 -6 6 Z', '#75ffe433', 'transparent'),
            (-1, 4, 'M-14 0 L0 -3 4 0 0 3 Z', '#9cffed', 'transparent'),
            (-3, 5, 'M-9 -9 L-34 -7 -10 -4 Z M-9 4 L-28 7 -9 9 Z', '#ffac56', 'transparent'),
            (0, 6, 'M21 0 L3 -6 -13 -16 -9 -5 -14 0 -9 5 -15 14 4 6 Z', '#e1fffc', '#88dcca'),
            (
                0,
                7,
                'M11 0 L0 -4 -4 0 0 4 Z M-4 -6 L-11 -13 -7 -6 Z M-4 6 L-12 12 -7 6 Z',
                '#167d94',
                'transparent',
            ),
        ],
    ) AS part
    |> SELECT part.*
);

CREATE COMPONENT cockpit() OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        FROM stars
        |> AGGREGATE
            layer(
                mark_canvas_rect(
                    fill => '#0e1229',
                    interactive => FALSE,
                    coord => canvas(view_box => [960, 600]),
                    WHERE i = 1
                ),
                mark_canvas_symbol(
                    x => x,
                    y => y,
                    size => value(area),
                    fill => value(if(area > 3, '#a7ccee', '#52608b')),
                    filled => TRUE,
                    interactive => FALSE,
                ),
            ) AS sky,
            mark_canvas_rect(
                fill => '#121b36f5',
                stroke => '#314669',
                corner_radius => 14,
                interactive => FALSE,
                WHERE i = 1
            ) AS panel,
            mark_canvas_rect(fill => 'transparent', interactive => FALSE WHERE i = 1) AS spacer,
            layer(
                mark_canvas_rect(
                    classes => ['button'],
                    corner_radius => 7,
                    interactive => FALSE,
                    WHERE i = 1
                ),
                mark_canvas_text(
                    x => 32,
                    y => 18,
                    text => 'FIRE',
                    fill => '#abffe6',
                    interactive => FALSE,
                    WHERE i = 1
                ),
                width => 64,
                height => 36,
            ) AS button,
    ) CROSS JOIN (
        FROM sprites AS m
        |> JOIN artwork AS a ON m.shape = a.shape
        |> AGGREGATE mark_canvas_path(
            x => cx,
            y => cy,
            angle => value(angle),
            path => outline,
            fill => value(paint),
            stroke => value(edge),
            stroke_width => value(if(edge = 'transparent', 0.0, 1.7)),
            interactive => FALSE,
            ORDER BY rock_id NULLS LAST, z
           ) AS bodies
    ) CROSS JOIN status
    |> EXTEND overlay(
        layer(sky, bodies),
        if(
            ifnull(alive, FALSE) AND focused,
            NULL,
            overlay(
                layer(panel, width => 316, height => 152),
                flex_column(
                    text_box(
                        CASE
                            WHEN alive IS NULL THEN 'D R I F T'
                            WHEN alive THEN 'Paused'
                            ELSE 'Flight over'
                        END,
                        font_size => 40,
                        font_weight => 800,
                        color => '#abffe6',
                    ),
                    text_box(
                        CASE
                            WHEN alive THEN 'Click to resume'
                            WHEN NOT focused THEN 'Click the field, then press Enter'
                            ELSE 'Press Enter to launch'
                        END,
                        font_size => 17,
                    ),
                    text_box(
                        '← → Turn   ·   ↑ Thrust   ·   Space Fire   ·   Tab Pause',
                        classes => ['sub'],
                    ),
                    gap => 12,
                    align_items => 'center',
                    padding => 12,
                ),
            ),
        ),
        relative_to => 'plot',
        clip => FALSE,
       ) AS field
    |> SELECT flex_column(
        flex(field, grow => 1),
        flex_row(
            text_box(
                if(focused, '◆  D R I F T', '◇  D R I F T'),
                font_weight => 800,
                font_size => 16,
                color => '#abffe6',
            ),
            flex(
                overlay(
                    layer(spacer, height => 16, min_width => 0, preferred_width => 200),
                    flex_wrap(
                        text_box('↑ Thrust', classes => ['sub']),
                        text_box('← → Turn', classes => ['sub']),
                        text_box('Space Fire', classes => ['sub']),
                        gap => 12,
                    ),
                    anchor => 'top_left',
                    stretch => 'x',
                    clip => TRUE,
                ),
                grow => 1,
            ),
            text_box(score, format => 'Score  %d', classes => ['readout']),
            text_box(wave, format => 'Wave  %d', classes => ['sub']),
            flex_row(button, role => 'fire', id => 'fire', interactive => TRUE, padding => 0),
            gap => 12,
            align_items => 'center',
        ),
        align_items => 'stretch',
        gap => 8,
       ) AS chart;
END;
FROM one_row
|> SELECT cockpit(id => 'game') AS chart;
