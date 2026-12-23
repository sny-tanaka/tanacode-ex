// 描いたページのうち、解けなかった画像を数える（render.js と scripts/pdfjs_check.mjs が使う。判定はここだけ）。
//
// pdf.js は、JPEG 2000・JBIG2 などの画像を解けないと、警告を出すだけで画像を空のまま描き進める（`stopAtErrors` でも
// 止まらない）。そこで、ページの命令の並びの中の画像が、中身（`data` か `bitmap`）を持っているかを見る。警告の字は
// 見ない。見る命令（pdf.js の evaluator が作る形）:
//
// - paintImageXObject・paintImageXObjectRepeat: 引数の頭が画像の id（objs か commonObjs に入る）。
// - paintImageMaskXObject・paintImageMaskXObjectRepeat: 引数の頭が `{ data }`。`data` はマスクの id（objs に入る）か、
//   中身そのもの（Type3 の字の形のとき）。
// - paintImageMaskXObjectGroup: 引数の頭が、そういう `{ data }` の並び。
// - paintInlineImageXObject・paintInlineImageXObjectGroup: 引数の頭が、中身を持つ画像そのもの。
// - paintSolidColorImageMask は中身を持たない（1 画素のマスク）ので見ない。
//
// インラインの画像とマスクは、解けないと pdf.js が命令ごと落とす（`stopAtErrors` なら、そこで止まる）。落ちた物は
// この並びに出てこないので数えられない。

const kinds = (pdfjs) => ({
  byId: [pdfjs.OPS.paintImageXObject, pdfjs.OPS.paintImageXObjectRepeat],
  mask: [pdfjs.OPS.paintImageMaskXObject, pdfjs.OPS.paintImageMaskXObjectRepeat],
  maskGroup: [pdfjs.OPS.paintImageMaskXObjectGroup],
  inline: [pdfjs.OPS.paintInlineImageXObject, pdfjs.OPS.paintInlineImageXObjectGroup],
});

// 共有の画像（`g_` で始まる id）は commonObjs に、ページだけの画像は objs に入る（pdf.js の決まり）。
const store = (page, id) => (id.startsWith('g_') ? page.commonObjs : page.objs);

const resolved = (objs, id) => new Promise((resolve) => objs.get(id, resolve));

const hasPixels = (image) => Boolean(image && (image.data || image.bitmap));

// 命令の並びの中の画像を、見分けの名前と、中身を確かめる仕事の並びにする。
const images = (pdfjs, page, list) => {
  const { byId, mask, maskGroup, inline } = kinds(pdfjs);
  const found = [];
  const byRef = (name, ref) => {
    // マスクの `data` は、id（字）か中身そのもの。
    if (typeof ref === 'string') found.push([ref, async () => hasPixels(await resolved(store(page, ref), ref))]);
    else found.push([name, async () => Boolean(ref)]);
  };
  list.fnArray.forEach((fn, index) => {
    const first = list.argsArray[index] && list.argsArray[index][0];
    if (byId.includes(fn)) byRef(`image ${index}`, first);
    else if (mask.includes(fn)) byRef(`mask ${index}`, first && first.data);
    else if (maskGroup.includes(fn)) (first || []).forEach((item, at) => byRef(`mask ${index}.${at}`, item && item.data));
    else if (inline.includes(fn)) found.push([`inline image ${index}`, async () => hasPixels(first)]);
  });
  // 同じ id の画像は 1 つに数える。
  return [...new Map(found).entries()];
};

// 中身を持たない画像の見分けの名前の並び。
export async function missingImages(pdfjs, page) {
  const list = await page.getOperatorList();
  const missing = [];
  for (const [name, check] of images(pdfjs, page, list)) {
    if (!(await check())) missing.push(name);
  }
  return missing;
}

// 命令の並びの中の画像の数（確かめのスクリプトが、画像のある PDF を読めたかを見るのに使う）。
export async function imageCount(pdfjs, page) {
  return images(pdfjs, page, await page.getOperatorList()).length;
}
