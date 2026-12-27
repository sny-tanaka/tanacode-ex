"""内蔵ブラウザがページに伝える状態を、手で確かめるためのページをこの Mac の中だけで開く。

使い方: python3 -I scripts/browser_state_page.py（終わるときは Ctrl+C）
"""

import http.server

PAGE = """<!doctype html><meta charset="utf-8"><title>状態の確認</title>
<script>const early = navigator.webdriver;</script>
<style>body{font:15px sans-serif;margin:24px}iframe{width:100%;height:56px;border:1px solid #999}</style>
<p id="value"></p>
<script>
const show = () => value.textContent = `読み込み時: ${early} / 今: ${navigator.webdriver}`;
show(); setInterval(show, 500);
</script>
"""
TOP = """<h1>自動操作中か（navigator.webdriver）</h1>
<p id="agent"></p>
<button id="popup">ポップアップを開く</button> <button id="blank">空のポップアップの値を読む</button>
<p id="direct"></p>
<p>別オリジンのフレーム:</p><iframe id="frame"></iframe>
<script>
agent.textContent = navigator.userAgent;
const other = location.hostname === 'localhost' ? '127.0.0.1' : 'localhost';
frame.src = `http://${other}:${location.port}/frame`;
popup.onclick = () => window.open('/', '', 'width=600,height=500');
blank.onclick = () => {
  const opened = window.open('', '', 'width=300,height=200');
  const first = opened.navigator.webdriver;
  setTimeout(() => {
    direct.textContent = `開いた直後: ${first} / 1 秒後: ${opened.navigator.webdriver}`;
    opened.close();
  }, 1000);
};
</script>
"""


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = PAGE if self.path == "/frame" else PAGE + TOP
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(body.encode())

    def log_message(self, *_args):
        pass


if __name__ == "__main__":
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    print(f"内蔵ブラウザで開いてください: http://localhost:{server.server_port}/", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
