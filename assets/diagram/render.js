// mermaid の図を 1 つ描き、PNG にしてアプリへ返す（src/diagram.rs）。
//
// - 図の文と色は job.json から読む（アプリが返す）。
// - 描いた SVG を、同じページの中の絵（blob: の URL）として canvas に描き、PNG の data URL を `result` へ送る。
//   mermaid が描けなければ、mermaid の原文を `error` へ送る。SVG は描けたが絵にできなければ、`image-error` へ
//   送る（わけの文言はアプリが決める。ここでは字を作らない）。どれも自分の番号の URL なので、ネットには出ない。
// - securityLevel は 'strict'（'sandbox' は図を data: の iframe に入れるので、CSP で止まる）。
// - 字は SVG の字（htmlLabels: false）で描く。HTML の字（foreignObject）は、canvas に描くと絵を取り出せなくなるため。
'use strict';

(async () => {
  const send = (path, body) => fetch(path, { method: 'POST', body });
  let element;
  let job;
  try {
    job = await (await fetch('job.json')).json();
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      theme: 'base',
      htmlLabels: false,
      flowchart: { htmlLabels: false },
      fontFamily: job.fontFamily,
      themeVariables: { ...job.themeVariables, fontFamily: job.fontFamily },
    });
    const { svg } = await mermaid.render('diagram', job.source);
    const stage = document.getElementById('stage');
    stage.innerHTML = svg;
    element = stage.querySelector('svg');
  } catch (error) {
    await send('error', String((error && error.message) || error));
    return;
  }
  try {
    const box = element.viewBox.baseVal;
    const width = box && box.width > 0 ? box.width : element.getBoundingClientRect().width;
    const height = box && box.height > 0 ? box.height : element.getBoundingClientRect().height;
    // 大きな図は、長い辺が上限に収まるよう倍率を下げる。
    const scale = Math.min(job.scale, job.maxSide / Math.max(width, height, 1));
    element.setAttribute('width', String(width));
    element.setAttribute('height', String(height));
    const markup = new XMLSerializer().serializeToString(element);
    const url = URL.createObjectURL(new Blob([markup], { type: 'image/svg+xml' }));
    const image = new Image();
    await new Promise((resolve, reject) => {
      image.onload = resolve;
      image.onerror = reject;
      image.src = url;
    });
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.ceil(width * scale));
    canvas.height = Math.max(1, Math.ceil(height * scale));
    const context = canvas.getContext('2d');
    context.scale(scale, scale);
    context.drawImage(image, 0, 0, width, height);
    URL.revokeObjectURL(url);
    await send('result', canvas.toDataURL('image/png'));
  } catch {
    // 絵にできない（SVG が絵として読めない・canvas から取り出せない）。
    await send('image-error', '');
  }
})();
