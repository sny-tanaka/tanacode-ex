/* @ds-bundle: {"format":4,"namespace":"TX","components":[{"name":"Surfaces"},{"name":"NeonGradient"},{"name":"IconSet"},{"name":"Button"},{"name":"IconButton"},{"name":"ToggleButton"},{"name":"TextField"},{"name":"Composer"},{"name":"ComposerTray"},{"name":"Select"},{"name":"ModelPicker"},{"name":"Choice"},{"name":"Segmented"},{"name":"Stepper"},{"name":"GridPicker"},{"name":"Menu"},{"name":"Popover"},{"name":"Suggestions"},{"name":"Tooltip"},{"name":"Dialog"},{"name":"ListRow"},{"name":"ListHeader"},{"name":"Tabs"},{"name":"ActivityBar"},{"name":"Header"},{"name":"Card"},{"name":"AwaitCard"},{"name":"ToolCard"},{"name":"Post"},{"name":"EventRow"},{"name":"AgentTurn"},{"name":"Markdown"},{"name":"Indicator"},{"name":"Gauge"},{"name":"Toast"},{"name":"Notification"},{"name":"Banner"},{"name":"EmptyState"},{"name":"Avatar"},{"name":"WorkflowGraph"},{"name":"Skeleton"},{"name":"ScreenChannel"},{"name":"ScreenThread"},{"name":"ScreenAgent"},{"name":"DialogChannelCreate"},{"name":"DialogAgentEdit"},{"name":"DialogConfirm"},{"name":"States"}]} */
/* tanacode-ex — 見本の描画だけに使う小さな道具。
   アイコンは tanacode の線画の決まり（24 の方眼・線の端と角は丸）で描いた「見本の代わり」です。
   実装では tanacode の本物のアイコンを使い、形はそちらに従います。 */
(function () {
  var P = {
    add: 'M12 5v14M5 12h14',
    close: 'M6 6l12 12M18 6L6 18',
    minus: 'M5 12h14',
    check: 'M5 12.5l4.5 4.5L19 7',
    'chevron-down': 'M6 9l6 6 6-6',
    'chevron-right': 'M9 6l6 6-6 6',
    'chevron-up': 'M6 15l6-6 6 6',
    'arrow-up': 'M12 19V5M6 11l6-6 6 6',
    'arrow-down': 'M12 5v14M6 13l6 6 6-6',
    'arrow-left': 'M19 12H5M11 6l-6 6 6 6',
    'arrow-right': 'M5 12h14M13 6l6 6-6 6',
    edit: 'M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16zM13.5 6.5l4 4',
    trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5',
    archive: 'M3 5a1 1 0 0 1 1-1h16a1 1 0 0 1 1 1v3H3zM5 8v11a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V8M10 12h4',
    unarchive: 'M3 5a1 1 0 0 1 1-1h16a1 1 0 0 1 1 1v3H3zM5 8v11a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V8M12 17v-5M9.5 14.5L12 12l2.5 2.5',
    more: 'M5.5 12h.01M12 12h.01M18.5 12h.01',
    send: 'M4 12L20 4l-6 16-3-7zM11 13l9-9',
    stop: 'M7 6h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1z',
    schedule: 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM12 7v5l3 2',
    search: 'M11 4.5a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13zM16 16l4 4',
    files: 'M9 3h6l4 4v11H9zM15 3v4h4M5 7v14h10',
    file: 'M6 3h8l5 5v13H6zM14 3v5h5',
    folder: 'M3 7a1 1 0 0 1 1-1h5l2 2h9a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z',
    branch: 'M6 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM6 16a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM18 6a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM6 8v8M18 10v1a4 4 0 0 1-4 4H8',
    globe: 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18',
    terminal: 'M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM7 9l3 3-3 3M12 15h5',
    settings: 'M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4',
    gear: 'M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM12 3v2.5M12 18.5V21M3 12h2.5M18.5 12H21M5.6 5.6l1.8 1.8M16.6 16.6l1.8 1.8M5.6 18.4l1.8-1.8M16.6 7.4l1.8-1.8M12 5.5a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13z',
    hash: 'M9.5 4L7.5 20M16.5 4l-2 16M4.5 9h15M4 15h15',
    at: 'M12 8.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7zM15.5 12v1.5a2.5 2.5 0 0 0 5 0V12a8.5 8.5 0 1 0-3.5 6.9',
    paperclip: 'M20 11.5l-7.8 7.8a5 5 0 0 1-7-7L13 4.5a3.3 3.3 0 0 1 4.7 4.7l-7.8 7.8a1.7 1.7 0 0 1-2.4-2.4L14.6 7.5',
    image: 'M5 5h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM8.5 8.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3zM21 15l-5-5-9 9',
    thread: 'M3 4h12v9H8l-3 3v-3H3zM18 8h3v9h-2v3l-3-3h-5v-1',
    question: 'M4 4h16v12H9l-5 4zM10 8.5a2 2 0 1 1 2.6 1.9c-.4.2-.6.5-.6 1M12 13.5h.01',
    chat: 'M4 4h16v12H9l-5 4z',
    user: 'M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM4 20c1-4 4-6 8-6s7 2 8 6',
    users: 'M9 4.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7zM2.5 19.5c.8-3.5 3.3-5 6.5-5s5.7 1.5 6.5 5M16 4.6a3.5 3.5 0 0 1 0 6.8M18 14.6c2 .6 3.2 2.2 3.6 4.9',
    'user-add': 'M10 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM3 20c1-4 3.6-6 7-6 1.4 0 2.6.3 3.6.9M18 14v6M15 17h6',
    plug: 'M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4',
    crown: 'M4 19h16M5 16L4 7l4.5 3.5L12 5l3.5 5.5L20 7l-1 9z',
    warning: 'M12 3.5l9.5 16.5h-19zM12 10v4M12 17h.01',
    'info-circle': 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM12 11v5.5M12 7.5h.01',
    'error-circle': 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM9 9l6 6M15 9l-6 6',
    'check-circle': 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM8 12.5l3 3 5-6',
    'alert-circle': 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM12 7v6M12 16.5h.01',
    bell: 'M6 16v-5a6 6 0 0 1 12 0v5l2 2H4zM10 21h4',
    copy: 'M10 8h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-8a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2zM16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2',
    play: 'M7 4.5l12 7.5-12 7.5z',
    eye: 'M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z',
    code: 'M8 7l-5 5 5 5M16 7l5 5-5 5',
    columns: 'M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM12 4v16',
    reload: 'M20 12a8 8 0 1 1-2.3-5.7M20 4v5h-5',
    export: 'M12 15V3M7 8l5-5 5 5M5 14v5a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-5',
    download: 'M12 3v12M7 10l5 5 5-5M5 20h14',
    compress: 'M8 3l4 4 4-4M8 21l4-4 4 4M4 12h16',
    context: 'M6 3h12a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM8.5 8h7M8.5 12h7M8.5 16h4',
    checklist: 'M4 6l1.5 1.5L8 5M4 12l1.5 1.5L8 11M4 18l1.5 1.5L8 17M11 6h9M11 12h9M11 18h9',
    mcp: 'M6 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM18 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM12 16a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM8 6h8M7 8l4 8M17 8l-4 8',
    lock: 'M7 11h10a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-6a2 2 0 0 1 2-2zM8 11V8a4 4 0 0 1 8 0v3',
    'external-link': 'M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5',
    pin: 'M9 3h6l-1 6 4 4H6l4-4zM12 13v8',
    undo: 'M8 7l-4 4 4 4M4 11h10a5 5 0 0 1 0 10h-3',
    'add-stamp': 'M20 12a8.5 8.5 0 1 1-8-8.5M8.5 14.5a4 4 0 0 0 6 0M9 9.5h.01M14 9.5h.01M19 2v6M16 5h6',
    rename: 'M5 7h9a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V9a2 2 0 0 1 2-2zM20 4v16M18 4h4M18 20h4',
    reveal: 'M3 7a1 1 0 0 1 1-1h5l2 2h9a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM10 15l5-5M11.5 10H15v3.5',
    'case': 'M3 18l4.5-12L12 18M4.7 14h5.6M17.5 12a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM20.5 11v7',
    regex: 'M17 4v8M13.5 6l7 4M20.5 6l-7 4M6 16.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3z',
    sort: 'M7 4v16M3 16l4 4 4-4M13 6h8M13 11h6M13 16h4',
    busy: 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM8 12h8',
    away: 'M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z',
    logout: 'M14 4h5v16h-5M10 8l-4 4 4 4M6 12h10',
    flow: 'M5 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM19 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM12 16a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM5 8c0 5 7 3 7 8M19 8c0 5-7 3-7 8',
    key: 'M8 11a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM11 12l9-9M17 6l3 3M14.5 8.5l2 2',
    diff: 'M6 3h12a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM12 7v6M9 10h6M9 17h6',
    walkthrough: 'M4 20l4-8 4 4 4-9 4 4',
    translate: 'M4 5h8M8 3v2M5.5 5c1 4 3.5 6.5 6.5 7.5M10.5 5c-1 4-3.5 6.5-6.5 7.5M13 21l4-9 4 9M14.5 18h5',
    rewind: 'M11 6l-7 6 7 6zM20 6l-7 6 7 6z',
    push: 'M12 15V4M8 8l4-4 4 4M5 20h14',
    pull: 'M12 4v11M8 11l4 4 4-4M5 20h14',
    fetch: 'M4 12a8 8 0 0 1 14-5M18 3v4h-4M20 12a8 8 0 0 1-14 5M6 21v-4h4',
    commit: 'M12 8.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7zM3 12h5.5M15.5 12H21',
    monitor: 'M5 4h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM8 20h8M12 16v4',
    'cli-agent': 'M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM7 9l3 3-3 3M16 10.5v5M13.5 13h5',
    'cloud-api': 'M7 18a4.5 4.5 0 0 1-.6-9 6 6 0 0 1 11.4 1.6A3.8 3.8 0 0 1 17.5 18z',
    'local-model': 'M8 6h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2zM9.5 2.5V6M14.5 2.5V6M9.5 18v3.5M14.5 18v3.5M2.5 9.5H6M2.5 14.5H6M18 9.5h3.5M18 14.5h3.5',
    'custom-endpoint': 'M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1',
    filter: 'M4 5h16l-6 8v6l-4-2v-4z',
    worktree: 'M6 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM6 8v12M6 14h6a2 2 0 0 1 2 2v0M14 14h4a2 2 0 0 0 2-2V8',
    tasks: 'M5 4h14a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM8 9h8M8 13h8M8 17h5',
    'list-view': 'M4 6h16M4 12h16M4 18h16',
    'tree-view': 'M4 6h16M8 6v12M8 12h12M8 18h12',
    parent: 'M9 3h6a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM4 16h4a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1zM16 16h4a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1h-4a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1zM12 8v4M6 12h12M6 12v4M18 12v4'
  };
  var FILL = { more: 1 };
  var PROPOSED = ['gear', 'hash', 'at', 'paperclip', 'image', 'thread', 'question', 'user-add', 'plug', 'crown', 'rename', 'reveal', 'case', 'regex', 'sort', 'busy', 'filter', 'cli-agent', 'cloud-api', 'local-model', 'custom-endpoint'];
  var SW = { 14: 2.2, 18: 1.9, 20: 1.8, 24: 1.6 };
  function svg(name, size) {
    size = +size || 18;
    var d = P[name] || P.add;
    var sw = SW[size] || 1.9;
    var extra = name === 'more' ? ' stroke-width="' + (sw * 1.6) + '"' : '';
    return '<svg class="tx-svg" width="' + size + '" height="' + size + '" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="' + sw + '"' + extra + ' stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="' + d + '"/></svg>';
  }
  function hydrate(root) {
    var els = (root || document).querySelectorAll('i[data-i]');
    for (var k = 0; k < els.length; k++) {
      var el = els[k];
      if (el.getAttribute('data-done')) continue;
      el.innerHTML = svg(el.getAttribute('data-i'), el.getAttribute('data-s'));
      el.className = (el.className ? el.className + ' ' : '') + 'tx-i';
      el.setAttribute('data-done', '1');
    }
  }
  var api = { icons: P, names: Object.keys(P), proposed: PROPOSED, svg: svg, hydrate: hydrate };
  window.TX = api;
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', function () { hydrate(); });
  else hydrate();
})();
