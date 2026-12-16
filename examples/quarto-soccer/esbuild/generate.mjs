// A 10-second switch of play at 5 Hz. Coordinates are metres.
// Each outfield player's waypoints are at 0, 6 and 10 seconds.
import { mkdirSync, writeFileSync } from "node:fs";
import { polygonContains, polygonHull, polygonArea } from "d3-polygon";
import { zone } from "./zone.js";
import assert from "node:assert/strict";

const blue = [
  [[37,16],[39,16],[55,15]], [[34,28],[36,27],[52,26]],
  [[34,42],[36,41],[52,40]], [[40,54],[42,53],[58,52]],
  [[52,31],[61,32],[68,30]], [[58,45],[76,52],[79,51]],
  [[61,23],[81,16],[84,15]], [[74,10],[90,8],[94,10]],
  [[74,33],[93,31],[95,29]], [[74,57],[86,56],[90,55]],
];
const red = [
  [[79,11],[92,12],[96,12]], [[81,27],[95,23],[98,23]],
  [[81,40],[94,36],[97,35]], [[79,56],[91,49],[94,48]],
  [[68,19],[81,12],[86,13]], [[66,31],[79,24],[84,24]],
  [[66,44],[80,36],[84,37]], [[64,56],[78,48],[82,48]],
  [[49,39],[62,34],[67,32]], [[50,26],[64,22],[69,20]],
];
function point(path, t) {
  const i = t < 6 ? 0 : 1;
  const f = i ? (t-6)/4 : t/6;
  return path[i].map((v,j) => +(v + (path[i+1][j]-v)*f).toFixed(2));
}
const frames = ["frame_id,elapsed_s,ball_x_m,ball_y_m"];
const players = ["team,frame_id,player_id,x_m,y_m,attacks_right,is_goalkeeper"];
const snapshots = [];
for (let frame = 0; frame <= 50; frame++) {
  const t = frame / 5;
  const ball = t <= 3 ? [59 + 8.5*t,45 - 12*t]
    : point([[79,11],[90,7],[93,11]], t);
  frames.push([frame,t.toFixed(1),...ball].join(","));
  for (const [team, paths] of [["Blue",blue],["Red",red]]) {
    const pts = paths.map(path => point(path,t));
    pts.forEach(([x,y],i) => players.push([team,frame,i+2,x.toFixed(2),y.toFixed(2),team==="Blue",false].join(",")));
    if (team==="Blue" && [0,6,10].includes(t)) {
      snapshots.push([pts.filter(p=>polygonContains(zone(),p)).length,Math.abs(polygonArea(polygonHull(pts)))]);
    }
  }
}
assert.deepEqual(snapshots.map(s=>s[0]),[2,5,5]);
assert(snapshots[1][1]>snapshots[0][1] && snapshots[2][1]<snapshots[1][1]);
mkdirSync("../data",{recursive:true});
for (const [name, rows] of Object.entries({frames,players,zone:["vertex,x_m,y_m",...zone().map(([x,y],i)=>[i,x,y].join(","))]})) {
  writeFileSync("../data/"+name+".csv",rows.join("\n")+"\n");
}
