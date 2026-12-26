MODULE types;

-- Core 2D ECS spatial & geometry component types (composed via Alias.*).
CREATE PUBLIC TYPE Vec2<T = FLOAT64> AS STRUCT<x T, y T>;
CREATE PUBLIC TYPE Size2<T = FLOAT64> AS STRUCT<w T, h T>;
CREATE PUBLIC TYPE Box2D AS STRUCT<Vec2.*, Size2.*>;
CREATE PUBLIC TYPE Body AS STRUCT<Vec2.*, radius FLOAT64>;
CREATE PUBLIC TYPE Pose AS STRUCT<Vec2.*, angle FLOAT64>;

-- Pure spatial/lifecycle FX component types (no CSS/rendering style fields).
CREATE PUBLIC TYPE Particle AS STRUCT<pos Vec2, vel Vec2, size FLOAT64, age FLOAT64, max_age FLOAT64,>;
CREATE PUBLIC TYPE Callout AS STRUCT<label STRING, pos Vec2, vel Vec2, age FLOAT64, max_age FLOAT64,>;
CREATE PUBLIC TYPE RingBurst AS STRUCT<pos Body, age FLOAT64>;

-- Shared pointer/drag gesture state (closed discriminated union; idle carries no coordinates).
CREATE PUBLIC TYPE DragIdle AS STRUCT<kind 'idle'>;
CREATE PUBLIC TYPE DragPulling AS STRUCT<kind 'pulling', origin Vec2, pos Vec2>;
CREATE PUBLIC TYPE DragReleased AS STRUCT<kind 'released', origin Vec2, pos Vec2>;
CREATE PUBLIC TYPE DragState AS DragIdle | DragPulling | DragReleased;

-- Shared base fields for GameState reducers (parameterized Phase: string enum or tagged union)
-- and single frame clock.
CREATE PUBLIC TYPE GameBase<Phase = 'ready' | 'playing' | 'over'> AS STRUCT<
    phase Phase,
    score INT64,
    best INT64,
>;
CREATE PUBLIC TYPE FrameTick AS STRUCT<now TIMESTAMP, dt FLOAT64>;
