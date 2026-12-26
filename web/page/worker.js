// the analyzer on one thread, and with threads over a shared memory. the wasm of the one
// started is loaded when it is
// @ts-types="./wasm/choon_web.d.ts"
import * as one from "./wasm/choon_web.js";
// @ts-types="./threads/choon_web.d.ts"
import * as pool from "./threads/choon_web.js";

/**
 * where the page reads how far a file is and writes that it is canceled, in the memory the
 * analyzer shares with its threads
 * @typedef {{ memory: WebAssembly.Memory, progressAt: number, canceledAt: number }} Shared
 */

/** @typedef {{ version: number, shared?: Shared } | { result: string } | { error: string }} Posted */

/** @param {Posted} message */
function post(message) {
  postMessage(message);
}

/** @param {string} wasm the module as base64 */
function bytes(wasm) {
  const binary = atob(wasm);
  const module = new Uint8Array(binary.length);
  for (let at = 0; at < binary.length; at++) module[at] = binary.charCodeAt(at);
  return module;
}

async function threaded() {
  const { default: wasm } = await import("./threads/choon_web_wasm.js");
  const { memory } = pool.initSync({ module: bytes(wasm) });
  await pool.initThreadPool(navigator.hardwareConcurrency);
  /** @type {Shared} */
  const shared = { memory, progressAt: pool.progressAt(), canceledAt: pool.canceledAt() };
  return { check: pool.check, about: { version: pool.version(), shared } };
}

async function single() {
  const { default: wasm } = await import("./wasm/choon_web_wasm.js");
  one.initSync({ module: bytes(wasm) });
  return { check: one.check, about: { version: one.version() } };
}

// with threads where the browser lets the page share memory, which takes the headers of
// `_headers`, and on one thread elsewhere
async function start() {
  if (self.crossOriginIsolated) {
    try {
      return await threaded();
    } catch {
      // a browser that shares memory can still refuse this much of it, or a pool of workers.
      // the build on one thread reads the same files
    }
  }
  return await single();
}

const started = start();
started.then(({ about }) => post(about));

/** @param {MessageEvent<File>} event */
onmessage = async ({ data: file }) => {
  const { check } = await started;
  let read;
  try {
    read = new Uint8Array(await file.arrayBuffer());
  } catch {
    post({ error: "the browser could not read the file" });
    return;
  }
  try {
    post({ result: check(read, "") });
  } catch (error) {
    if (error instanceof Error && error.constructor === Error) post({ error: error.message });
    else reportError(error);
  }
};
