import { createSHA256 } from "hash-wasm";

const sha = await createSHA256();
const encoder = new TextEncoder();

export default function sha256(text) {
  return text === null ? null : sha.init().update(encoder.encode(text)).digest();
}
