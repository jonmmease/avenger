CREATE FUNCTION simulate(xs FLOAT64, ys FLOAT64) OVER w
RETURNS STRUCT<x FLOAT64, y FLOAT64, vy FLOAT64, hits FLOAT64> LANGUAGE js
OPTIONS (library = ['@dimforge/rapier2d-compat@0.17.3'])
AS r"""
  const { init, World, RigidBodyDesc, ColliderDesc } = libraries["@dimforge/rapier2d-compat"];
  const missing = !("console" in globalThis);
  if (missing) globalThis.console = { warn() {} };
  try {
    await init();
  } finally {
    if (missing) delete globalThis.console;
  }

  export default function simulate(xs, ys) {
    const world = new World({ x: 0, y: -9.8 });
    try {
      const bodies = Array.from({ length: xs.length }, (_, i) => {
        const body = world.createRigidBody(
          RigidBodyDesc.dynamic().setTranslation(xs.get(i), ys.get(i))
        );
        world.createCollider(ColliderDesc.ball(1), body);
        return body;
      });
      for (let step = 0; step < 60; ++step) world.step();
      return bodies.map(body => {
        const point = body.translation();
        let hits = 0;
        world.intersectionsWithPoint(point, collider => {
          const center = collider.translation();
          if (Math.hypot(center.x - point.x, center.y - point.y) <= 1) ++hits;
          return true;
        });
        return { x: point.x, y: point.y, vy: body.linvel().y, hits };
      });
    } finally {
      world.free();
    }
  }
""";

FROM UNNEST([0, 17, 34, 51, 4, 21, 38, 55, 8, 25, 42, 59, 12, 29, 46, 63, 16, 33, 50, 3, 20, 37, 54, 7, 24, 41, 58, 11, 28, 45, 62, 15, 32, 49, 2, 19, 36, 53, 6, 23, 40, 57, 10, 27, 44, 61, 14, 31, 48, 1, 18, 35, 52, 5, 22, 39, 56, 9, 26, 43, 60, 13, 30, 47]) AS id
|> EXTEND DIV(MOD(id, 8), 2) * 6.0 + MOD(id, 2) * 1.9 AS x0, 10.0 + DIV(id, 8) * 3.0 AS y0
|> EXTEND simulate(x0, y0) OVER (ORDER BY id) AS body
|> SELECT id, body.x AS x, body.y AS y, body.vy AS vy, body.hits AS hits
|> ORDER BY id;
