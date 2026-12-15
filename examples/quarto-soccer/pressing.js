import { zone } from "./zone.js";
import { polygonContains } from "d3-polygon";

// A coach-drawn zone on a 105 × 68 m pitch, attacking toward increasing x.
export default function inTargetZone(x, y) {
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  return polygonContains(zone(), [x, y]);
}
