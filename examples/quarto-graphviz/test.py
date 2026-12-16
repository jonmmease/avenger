"""Check the committed guest with the native CLI. No Graphviz installation required."""

import json
import math
import os
from pathlib import Path
import subprocess

root = Path(__file__).resolve().parent
sql = (root / "positions.av.sql").read_text()


def query(source, error=None):
    result = subprocess.run(
        [os.environ.get("AVENGER", "avenger"), "query", "--offline", "--allow-wasm",
         "--output", "json", "--limit", "all", source],
        cwd=root, capture_output=True, text=True,
    )
    if error:
        assert result.returncode and error in result.stderr, result.stderr
        return
    assert result.returncode == 0, result.stderr
    rows = json.loads(result.stdout)
    assert all(math.isfinite(row[key]) for row in rows for key in ("x", "y"))
    return rows


rows = query(sql)
assert len(rows) == 8
assert [(r["id"], r["x"], r["y"]) for r in rows[:4]] == [
    (r["id"], r["x"], r["y"]) for r in rows[4:]
]
for graph in (1, 2):
    points = {row["id"]: row["y"] for row in rows if row["graph_id"] == graph}
    for middle in ("report", "tests"):
        assert points["build"] > points[middle] > points["publish"]

query(sql.replace("'report' AS id", "'build' AS id"), "Duplicate node ID")
query(sql.replace("'publish' AS id", "CAST(NULL AS STRING) AS id"), "Null node")
query(sql.replace("['report', 'tests']", "['report', CAST(NULL AS STRING)]"), "Null node")
query(sql.replace("|> EXTEND", "|> WHERE graph_id = 2 OR id != 'build'\n|> EXTEND"), "Unknown parent")
for change in ("['publish']", "['build']", "['tests', 'tests']", "CAST(NULL AS ARRAY<STRING>)"):
    assert len(query(sql.replace("ARRAY<STRING>[]", change))) == 8
for node in ("", "label] -> other 🐬"):
    assert node in {row["id"] for row in query(sql.replace("'publish'", f"'{node}'"))}

# Both keys have the same prefix before a NUL and the same byte length.
nul_ids = sql.replace("'report'", r"'a\x00r'").replace("'tests'", r"'a\x00t'")
assert len(query(nul_ids)) == 8
assert query(sql.replace("|> EXTEND", "|> WHERE FALSE\n|> EXTEND")) == []

prefix = sql.split("-- Node IDs")[0]
for n in (1, 500, 5001):
    source = prefix + f"""
        FROM UNNEST(GENERATE_ARRAY(1, {n})) AS i
        |> EXTEND CAST(i AS STRING) AS id,
                  IF(i=1, ARRAY<STRING>[], [CAST(DIV(i,2) AS STRING)]) AS parents
        |> EXTEND dot_layout(id, parents) OVER (ORDER BY i) AS pos
        |> SELECT pos.x AS x, pos.y AS y
    """
    if n > 5000:
        query(source, "at most 5000 nodes")
    else:
        assert len(query(source)) == n

query(prefix + """
    FROM UNNEST(GENERATE_ARRAY(1, 10001)) AS n
    |> AGGREGATE ARRAY_AGG('a') AS parents
    |> EXTEND dot_layout('a', parents) OVER (ORDER BY 1) AS pos
    |> SELECT pos.x AS x, pos.y AS y
""", "at most 10000 edges")
