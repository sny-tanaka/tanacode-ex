// 同梱の pdf.js（assets/vendor/pdfjs/）が、同梱の wasm/ の部品で PDF の中の画像を解けるかを確かめます（Node で動かす。
// 本物の CEF は使わない）。アプリの中だけのページは CSP で WebAssembly を止めるので、代わりの JS（useWasm: false）の道も
// 確かめます。`stopAtErrors` で開くので、画像を解けなければ止まって失敗します。
//
//   node scripts/pdfjs_check.mjs testdata/pdf/jpx.pdf                  # 解ける（終わりの値 0）
//   node scripts/pdfjs_check.mjs testdata/pdf/jpx.pdf --without-parts  # 部品が無ければ解けない（終わりの値 1）
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

import { imageCount, missingImages } from '../assets/pdf_page/missing.js';

const vendor = new URL('../assets/vendor/pdfjs/', import.meta.url);

// scripts/pdfjs_vendor.py の pack を戻す（名前の長さ・名前・中身の長さ・中身。長さは 4 バイトの LE）。
const unpack = (bytes, dir) => {
  let at = 0;
  const take = () => {
    const length = bytes.readUInt32LE(at);
    const body = bytes.subarray(at + 4, at + 4 + length);
    at += 4 + length;
    return body;
  };
  while (at < bytes.length) {
    const name = take().toString('utf8');
    writeFileSync(join(dir, name), take());
  }
};

// 同梱の pdf.js は、新しい Chromium（アプリの CEF）にある関数を使う。Node にまだ無い物だけ、ここで足す（アプリには入れない）。
const define = (target, name, value) => {
  if (!(name in target)) Object.defineProperty(target, name, { value, writable: true, configurable: true });
};
define(Uint8Array.prototype, 'toHex', function () {
  return Buffer.from(this.buffer, this.byteOffset, this.byteLength).toString('hex');
});
define(Uint8Array.prototype, 'toBase64', function () {
  return Buffer.from(this.buffer, this.byteOffset, this.byteLength).toString('base64');
});
define(Uint8Array, 'fromBase64', (text) => new Uint8Array(Buffer.from(text, 'base64')));
for (const Kind of [Map, WeakMap]) {
  define(Kind.prototype, 'getOrInsertComputed', function (key, compute) {
    if (!this.has(key)) this.set(key, compute(key));
    return this.get(key);
  });
  define(Kind.prototype, 'getOrInsert', function (key, value) {
    if (!this.has(key)) this.set(key, value);
    return this.get(key);
  });
}
define(Math, 'sumPrecise', (values) => {
  let sum = 0;
  for (const value of values) sum += value;
  return sum;
});

const wasmDir = mkdtempSync(join(tmpdir(), 'tanacode-ex-pdfjs-wasm-'));
// `--without-parts` では部品を置かない（この確かめが、部品が無ければ失敗することを見る）。
if (process.argv[3] !== '--without-parts') unpack(readFileSync(new URL('wasm.pack', vendor)), wasmDir);

const pdfjs = await import(new URL('pdf.min.mjs', vendor).href);
pdfjs.GlobalWorkerOptions.workerSrc = new URL('pdf.worker.min.mjs', vendor).href;

const data = readFileSync(process.argv[2]);
let failed = false;
for (const useWasm of [true, false]) {
  const task = pdfjs.getDocument({
    data: new Uint8Array(data),
    wasmUrl: `${pathToFileURL(wasmDir).href}/`,
    useWasm,
    stopAtErrors: true,
    isEvalSupported: false,
    verbosity: 0,
  });
  const pdf = await task.promise;
  for (let number = 1; number <= pdf.numPages; number++) {
    const page = await pdf.getPage(number);
    try {
      const count = await imageCount(pdfjs, page);
      if (count === 0) throw new Error('no image was painted');
      // アプリのページ（render.js）と同じ判定で、解けなかった画像を数える。
      const missing = await missingImages(pdfjs, page);
      if (missing.length > 0) throw new Error(`images not decoded: ${missing.join(', ')}`);
      console.log(`useWasm=${useWasm} page ${number}: ${count} image(s) decoded`);
    } catch (error) {
      failed = true;
      console.log(`useWasm=${useWasm} page ${number}: FAILED ${error.message || error}`);
    }
  }
  await task.destroy();
}
process.exit(failed ? 1 : 0);
