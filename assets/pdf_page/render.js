// PDF の選んだページを pdf.js で描き、PNG にしてアプリへ返す（src/pdf_pages.rs）。
//
// - 描くページと拡大率は job.json から読む（アプリが返す）。PDF は document.pdf（アプリが、選んだページだけに
//   した PDF を返す）。
// - ページごとに、描き終えたら（`page.render().promise` が終わったら）canvas の PNG を data URL で `page-<番号>` へ
//   送る。描けなかったページは、pdf.js の原文を `page-error-<番号>` へ送る。全部を終えたら `done` へ送る。PDF そのものを
//   読めなければ、原文を `failed` へ送る（わけの文言はアプリが決める。ここでは字を作らない）。どれも自分の番号の URL なので、
//   ネットには出ない。
// - 欠けたページを黙って「描けた」にしない: まず `stopAtErrors` で描く（壊れた所があると止まる）。止まったら、
//   止めずに描き直す。描いたあと、解けなかった画像（JPEG 2000・JBIG2 など。pdf.js は止まらず空のまま描く）を
//   missing.js で数える。解けなかった画像が実際にあるときだけ、PNG より先に、そのわけを `page-warning-<番号>` へ送る
//   （一部が欠けたページとして返る）。止まっても、描き直してそろったときは知らせない。
// - 日本語などの CMap は cmaps/、JPEG 2000・JBIG2 などの画像を解く部品は wasm/、標準の文字の形（Foxit）は
//   standard_fonts/ から読む（どれもアプリが返す）。CSP が WebAssembly を許さないので、pdf.js は wasm/ の代わりの JS
//   （*_nowasm_fallback.js）で解く。標準の文字の形は、埋め込まれていない Symbol と ZapfDingbats のときだけ
//   standard_fonts/ から読み、ほかは（`useSystemFonts` が既定で入るので）macOS の文字の形で描く（くわしくは
//   src/pdf_pages.rs の FONTS の注）。同梱していない Liberation の形も、macOS の文字の形になる。
// - eval を使わない（CSP で止まる）。
import * as pdfjs from './pdf.min.mjs';
import { missingImages } from './missing.js';

const send = (path, body) => fetch(path, { method: 'POST', body });
const message = (error) => String((error && error.message) || error);
const here = (path) => new URL(path, document.baseURI).href;

const open = (data, stopAtErrors) =>
  pdfjs.getDocument({
    // pdf.js は渡した配列を worker へ移すので、開くたびに写しを渡す。
    data: data.slice(),
    cMapUrl: here('cmaps/'),
    cMapPacked: true,
    wasmUrl: here('wasm/'),
    standardFontDataUrl: here('standard_fonts/'),
    stopAtErrors,
    isEvalSupported: false,
    enableXfa: false,
  }).promise;

const draw = async (pdf, number, job) => {
  const page = await pdf.getPage(number);
  try {
    const base = page.getViewport({ scale: 1 });
    // 大きなページは、長い辺が上限に収まるよう倍率を下げる。
    const scale = Math.min(job.scale, job.maxSide / Math.max(base.width, base.height, 1));
    const viewport = page.getViewport({ scale });
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.ceil(viewport.width));
    canvas.height = Math.max(1, Math.ceil(viewport.height));
    const context = canvas.getContext('2d');
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, canvas.width, canvas.height);
    await page.render({ canvasContext: context, viewport }).promise;
    const missing = await missingImages(pdfjs, page);
    return {
      png: canvas.toDataURL('image/png'),
      missing: missing.length > 0 ? `images could not be decoded: ${missing.join(', ')}` : null,
    };
  } finally {
    page.cleanup();
  }
};

try {
  pdfjs.GlobalWorkerOptions.workerSrc = here('pdf.worker.min.mjs');
  const job = await (await fetch('job.json')).json();
  const data = new Uint8Array(await (await fetch('document.pdf')).arrayBuffer());
  // 止める形で開けなかったわけ（止めない形で開けたら、どのページにも欠けたわけとして添える）。
  let strictError = null;
  const strict = await open(data, true).catch((error) => {
    strictError = error;
    return null;
  });
  // 止めない形でも開けなければ、PDF そのものを読めなかったことにする（`failed`）。
  let lenient = strict ? null : await open(data, false);
  for (const number of job.pages) {
    let drawn = null;
    try {
      if (!strict) throw strictError;
      drawn = await draw(strict, number, job);
    } catch {
      // 止まったら、止めずに描き直す（下）。止まったわけは知らせない: 描き直してそろったなら欠けていない。
    }
    try {
      if (!drawn) {
        lenient = lenient || (await open(data, false));
        drawn = await draw(lenient, number, job);
      }
      // 欠けた画像が実際にあるときだけ知らせる。
      if (drawn.missing) await send(`page-warning-${number}`, drawn.missing);
      await send(`page-${number}`, drawn.png);
    } catch (error) {
      await send(`page-error-${number}`, message(error));
    }
  }
  await send('done', '');
} catch (error) {
  await send('failed', message(error));
}
