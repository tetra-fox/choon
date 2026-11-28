// @ts-types="./wasm/choon_web.d.ts"
import { check, initSync, version } from "./wasm/choon_web.js";
import wasm from "./wasm/choon_web_wasm.js";

/** @typedef {{ version: number } | { result: string } | { error: string }} Posted */

/** @param {Posted} message */
function post(message) {
  postMessage(message);
}

const binary = atob(wasm);
const module = new Uint8Array(binary.length);
for (let at = 0; at < binary.length; at++) module[at] = binary.charCodeAt(at);
initSync({ module });
post({ version: version() });

/** @param {MessageEvent<File>} event */
onmessage = async ({ data: file }) => {
  let bytes;
  try {
    bytes = new Uint8Array(await file.arrayBuffer());
  } catch {
    post({ error: "the browser could not read the file" });
    return;
  }
  try {
    post({ result: check(bytes, "") });
  } catch (error) {
    if (error instanceof Error && error.constructor === Error) post({ error: error.message });
    else reportError(error);
  }
};
