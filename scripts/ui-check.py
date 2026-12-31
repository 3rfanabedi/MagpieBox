#!/usr/bin/env python3
"""Drive the MagpieBox web UI in headless Chromium for the UI tests.

usage: ui-check.py <base url> <session cookie file> <steps.json> [<width>]

Talks to Chromium over the DevTools protocol with the standard library
only (owner's decision 2026-10-31: Debian's Chromium, no Playwright).
Each step is one JSON object:

  {"go": "disks"}                    open #disks and wait for it to load
  {"click": "Next"}                  click the first enabled button, link or
                                     radio whose text starts with this
  {"set": ["Label", "value"]}        type into the field with this label
  {"tick": "Label", "on": true}      tick (or untick) a checkbox
  {"expect": "text"}                 fail unless the page shows this text
  {"wait_for": "text", "max": 20}    wait until it does (seconds)
  {"absent": "text"}                 fail if the page shows this text
  {"say": "name"}                    print "@@name" and wait for one line
                                     on stdin (the test acts meanwhile)
  {"check": true}                    fail on basic accessibility and layout
                                     problems: a page wider than the window,
                                     a form field without a label, a button
                                     or link without a name, an image
                                     without a text alternative
  {"js": "expression"}               evaluate; printed
  {"shot": "name"}                   screenshot into $MB_UI_SHOTS (if set);
                                     the whole page, in window-tall pieces,
                                     with "full": true or MB_UI_FULL=1.
                                     "exact": true names it name.webp (no
                                     step number, WebP, for the help pages);
                                     "tall": N takes the page down to N
                                     pixels; "el": "css" only that element.
                                     With $MB_UI_FORBID (comma-separated),
                                     an exact shot fails when the page or a
                                     field shows one of those words (the
                                     machine's own names and addresses)

With MB_UI_OWN_SCOPE=1 Chromium runs in a systemd scope of its own (its
memory is not counted with the hub's).

Every console error, warning or uncaught exception fails the run. Exit
status 0 when every step passed; the first failure is printed and exits 1.
"""
import base64, json, os, shutil, socket, struct, subprocess, sys, tempfile, time, urllib.request


def chromium():
    for c in [os.environ.get('MB_TEST_CHROMIUM'), 'chromium', 'chromium-browser', 'google-chrome']:
        if c and shutil.which(c):
            return shutil.which(c)
    sys.exit('no Chromium found (set MB_TEST_CHROMIUM)')


class Page:
    def __init__(self, width, height):
        # Busy CI runners sometimes lose a start (the free port taken in
        # between, or Chromium exiting early): try again on a new port and
        # profile, and show what Chromium said if every try fails.
        page, said = None, ''
        for attempt in range(3):
            page, said = self.launch(width, height)
            if page:
                break
            self.close()
            print('Chromium did not start (try %d of 3)' % (attempt + 1), flush=True)
        if not page:
            print('FAILED: Chromium did not start in 3 tries (30 s each at most); it said:\n' + said[-2000:], flush=True)
            sys.exit(1)
        url = page['webSocketDebuggerUrl']
        hostport, path = url[len('ws://'):].split('/', 1)
        host, p = hostport.split(':')
        self.s = socket.create_connection((host, int(p)))
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(('GET /%s HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n'
                        'Sec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n' % (path, hostport, key)).encode())
        buf = b''
        while b'\r\n\r\n' not in buf:
            buf += self.s.recv(4096)
        self.rest = buf.split(b'\r\n\r\n', 1)[1]
        self.mid = 0
        self.errors = []
        self.size = (width, height)

    @staticmethod
    def free_port():
        with socket.socket() as t:
            t.bind(('127.0.0.1', 0))
            return t.getsockname()[1]

    def launch(self, width, height):
        """Start Chromium; its page target, or None and what it printed."""
        self.prof = tempfile.mkdtemp(prefix='mb-ui-')
        port = self.free_port()
        self.log = open(os.path.join(self.prof, 'chromium.log'), 'w+')
        # MB_UI_OWN_SCOPE=1: Chromium in a control group of its own, so the
        # demo hub's memory figures (help-shots.sh) are the hub's alone.
        scope = ['systemd-run', '--scope', '--quiet', '--collect', '--'] if os.environ.get('MB_UI_OWN_SCOPE') == '1' else []
        self.proc = subprocess.Popen(
            scope + [chromium(), '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--disable-extensions',
             # A test tool: hubs with their own CA (tls = "auto") are fine.
             '--ignore-certificate-errors',
             '--remote-debugging-port=%d' % port, '--user-data-dir=' + self.prof, '--window-size=%d,%d' % (width, height), 'about:blank'],
            stdout=subprocess.DEVNULL, stderr=self.log)
        for _ in range(300):
            if self.proc.poll() is not None:
                break
            try:
                tabs = json.load(urllib.request.urlopen('http://127.0.0.1:%d/json/list' % port))
                return [t for t in tabs if t['type'] == 'page'][0], ''
            except Exception:
                time.sleep(0.1)
        self.log.flush()
        self.log.seek(0)
        return None, self.log.read()

    def close(self):
        self.log.close()
        self.proc.terminate()
        try:
            self.proc.wait(5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        shutil.rmtree(self.prof, ignore_errors=True)

    def send(self, obj):
        data = json.dumps(obj).encode()
        hdr = bytearray([0x81])
        n = len(data)
        if n < 126:
            hdr.append(0x80 | n)
        elif n < 65536:
            hdr += bytes([0x80 | 126]) + struct.pack('>H', n)
        else:
            hdr += bytes([0x80 | 127]) + struct.pack('>Q', n)
        mask = os.urandom(4)
        self.s.sendall(bytes(hdr) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def exact(self, n):
        while len(self.rest) < n:
            chunk = self.s.recv(1 << 20)
            if not chunk:
                raise ConnectionError('Chromium closed the connection')
            self.rest += chunk
        out, self.rest = self.rest[:n], self.rest[n:]
        return out

    def recv(self):
        msg = b''
        while True:
            b0, b1 = self.exact(2)
            n = b1 & 0x7f
            if n == 126:
                n = struct.unpack('>H', self.exact(2))[0]
            elif n == 127:
                n = struct.unpack('>Q', self.exact(8))[0]
            msg += self.exact(n)
            if b0 & 0x80:
                return json.loads(msg)

    def call(self, method, params=None):
        self.mid += 1
        self.s.settimeout(30)
        self.send({'id': self.mid, 'method': method, 'params': params or {}})
        while True:
            m = self.recv()
            if m.get('id') == self.mid:
                if 'error' in m:
                    raise RuntimeError('%s: %s' % (method, m['error']))
                return m.get('result', {})
            self.note(m)

    def note(self, m):
        meth, p = m.get('method'), m.get('params', {})
        if meth == 'Runtime.exceptionThrown':
            d = p['exceptionDetails']
            self.errors.append('exception: ' + (d.get('exception', {}).get('description') or d.get('text', ''))[:400])
        elif meth == 'Runtime.consoleAPICalled' and p['type'] in ('error', 'warning', 'assert'):
            self.errors.append('console %s: %s' % (p['type'], ' '.join(str(a.get('value', a.get('description', ''))) for a in p['args'])[:400]))
        elif meth == 'Log.entryAdded' and p['entry']['level'] in ('error', 'warning'):
            self.errors.append('log: ' + p['entry']['text'][:400])

    def pump(self, sec):
        self.s.settimeout(0.1)
        end = time.time() + sec
        while time.time() < end:
            try:
                self.note(self.recv())
            except socket.timeout:
                pass
        self.s.settimeout(30)

    def ev(self, expr):
        r = self.call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
        if 'exceptionDetails' in r:
            raise RuntimeError('script failed: ' + str(r['exceptionDetails'].get('exception', {}).get('description', r['exceptionDetails'])))
        return r.get('result', {}).get('value')


HELPERS = r"""
window.__mb = {
  text: function () { return document.body ? document.body.innerText : ''; },
  byText: function (t) {
    var all = [].slice.call(document.querySelectorAll('button,a,[role=radio]')).filter(function (x) {
      var s = x.textContent.trim(); return !x.disabled && (s === t || s.indexOf(t) === 0);
    });
    // With a dialog open, its buttons are what a person would press.
    var inDialog = all.filter(function (x) { return x.closest('[aria-modal=true]'); });
    return inDialog.length ? inDialog[0] : all[0];
  },
  field: function (label) {
    var l = [].slice.call(document.querySelectorAll('label')).filter(function (x) { return x.textContent.trim().indexOf(label) === 0; })[0];
    if (!l) return null;
    return l.htmlFor ? document.getElementById(l.htmlFor) : l.querySelector('input');
  },
  set: function (label, value) {
    var el = this.field(label); if (!el) return 'no field ' + label;
    var proto = el.tagName === 'SELECT' ? HTMLSelectElement.prototype : el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
    el.dispatchEvent(new Event(el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return 'ok';
  },
  audit: function () {
    var out = [], de = document.documentElement;
    if (de.scrollWidth > window.innerWidth + 1) {
      var wide = [].slice.call(document.querySelectorAll('body *')).filter(function (e) { var r = e.getBoundingClientRect(); return r.right > window.innerWidth + 1 && r.width > 0 && getComputedStyle(e).position !== 'fixed'; })
        .slice(0, 3).map(function (e) { return e.tagName.toLowerCase() + (e.className && typeof e.className === 'string' ? '.' + e.className.split(' ').join('.') : ''); });
      out.push('wider than the window (' + de.scrollWidth + ' > ' + window.innerWidth + 'px): ' + wide.join(', '));
    }
    function named(e) {
      if (e.getAttribute('aria-label') || e.getAttribute('aria-labelledby') || e.getAttribute('title')) return true;
      if (e.id && document.querySelector('label[for="' + e.id + '"]')) return true;
      return !!e.closest('label');
    }
    [].slice.call(document.querySelectorAll('input,select,textarea')).forEach(function (e) {
      if (e.type === 'hidden' || e.disabled && e.offsetParent === null) return;
      if (!named(e)) out.push('unlabelled ' + e.tagName.toLowerCase() + (e.name ? ' name=' + e.name : '') + (e.placeholder ? ' placeholder=' + e.placeholder : ''));
    });
    [].slice.call(document.querySelectorAll('button,a[href]')).forEach(function (e) {
      if (e.offsetParent === null) return;
      if (!(e.textContent || '').trim() && !e.getAttribute('aria-label') && !e.getAttribute('title')) out.push('nameless ' + e.tagName.toLowerCase() + ' ' + (e.className || ''));
    });
    [].slice.call(document.querySelectorAll('img')).forEach(function (e) { if (!e.hasAttribute('alt')) out.push('img without alt ' + e.src.slice(0, 60)); });
    return out;
  },
  check: function (label, on) { var el = this.field(label); if (!el) return 'no checkbox ' + label; if (el.checked !== on) el.click(); return 'ok'; }
};
"""


def main():
    base, cookiefile, stepfile = sys.argv[1:4]
    width = int(sys.argv[4]) if len(sys.argv) > 4 else 1280
    steps = json.load(open(stepfile))
    cookie = open(cookiefile).read().strip()
    shots = os.environ.get('MB_UI_SHOTS')
    pg = Page(width, 900)
    failed = None
    try:
        for m in ('Runtime.enable', 'Log.enable', 'Page.enable', 'Network.enable'):
            pg.call(m)
        pg.call('Emulation.setDeviceMetricsOverride', {'width': width, 'height': 900, 'deviceScaleFactor': 1, 'mobile': width < 700})
        pg.call('Network.setCookie', {'name': 'mb_session', 'value': cookie, 'url': base, 'secure': base.startswith('https'), 'httpOnly': True})
        pg.call('Page.addScriptToEvaluateOnNewDocument', {'source': HELPERS})
        n = 0
        for st in steps:
            label = json.dumps(st)[:120]
            if 'go' in st:
                pg.call('Page.navigate', {'url': base + '/#' + st['go']})
                pg.pump(st.get('wait', 2.0))
            elif 'click' in st:
                ok = pg.ev("(function(){var b=__mb.byText(%s); if(b){b.click(); return true;} return false;})()" % json.dumps(st['click']))
                if not ok:
                    failed = 'nothing to click: ' + st['click']
                pg.pump(st.get('wait', 1.0))
            elif 'set' in st:
                r = pg.ev('__mb.set(%s,%s)' % (json.dumps(st['set'][0]), json.dumps(st['set'][1])))
                if r != 'ok':
                    failed = r
                pg.pump(0.3)
            elif 'tick' in st:
                r = pg.ev('__mb.check(%s,%s)' % (json.dumps(st['tick']), 'true' if st.get('on', True) else 'false'))
                if r != 'ok':
                    failed = r
                pg.pump(0.3)
            elif 'expect' in st or 'wait_for' in st:
                want = st.get('expect') or st.get('wait_for')
                end = time.time() + (st.get('max', 15) if 'wait_for' in st else 0)
                while True:
                    if want in (pg.ev('__mb.text()') or ''):
                        break
                    if time.time() >= end:
                        failed = 'the page does not show %r; it shows:\n%s' % (want, (pg.ev('__mb.text()') or '')[:1500])
                        break
                    pg.pump(0.4)
            elif 'absent' in st:
                if st['absent'] in (pg.ev('__mb.text()') or ''):
                    failed = 'the page shows %r' % st['absent']
            elif 'say' in st:
                print('@@' + st['say'], flush=True)
                sys.stdin.readline()
                pg.pump(st.get('wait', 0.5))
            elif 'check' in st:
                probs = pg.ev('__mb.audit()') or []
                if probs:
                    failed = 'accessibility/layout:\n  ' + '\n  '.join(probs[:12])
            elif 'js' in st:
                print('js', pg.ev(st['js']))
                pg.pump(st.get('wait', 0.3))
            elif 'wait' in st:
                pg.pump(st['wait'])
            elif 'shot' in st and shots:
                n += 1
                os.makedirs(shots, exist_ok=True)
                name = os.path.join(shots, '%02d-%s' % (n, st['shot']))
                if st.get('exact'):
                    # For the help pages: a stable name, WebP (small), the
                    # window, a taller part of the page, or one element.
                    pg.pump(0.6)
                    seen = pg.ev("document.body.innerText + ' ' + [...document.querySelectorAll('input,textarea,select')].map(function(e){return e.value;}).join(' ')") or ''
                    for word in [w.strip() for w in os.environ.get('MB_UI_FORBID', '').split(',') if w.strip()]:
                        if word in seen:
                            failed = 'the page shows %r, which must not be in a public screenshot' % word
                    opts = {'format': 'webp', 'quality': 85}
                    if st.get('el'):
                        r = pg.ev("(function(){var e=document.querySelector(%s); if(!e) return null; e.scrollIntoView({block:'center'}); var b=e.getBoundingClientRect(); return [b.left+scrollX,b.top+scrollY,b.width,b.height];})()" % json.dumps(st['el']))
                        if not r:
                            # Not a dialog after all (an inline form): the
                            # window as it is, for a person to look at.
                            print('note: nothing matches %s; the window instead' % st['el'], flush=True)
                        else:
                            pad = 8
                            opts.update({'captureBeyondViewport': True, 'clip': {'x': max(0, r[0] - pad), 'y': max(0, r[1] - pad), 'width': r[2] + 2 * pad, 'height': r[3] + 2 * pad, 'scale': 1}})
                    elif st.get('tall'):
                        # A window as tall as the shot, so fixed parts (the
                        # sidebar) reach the bottom too; then back to 900.
                        tall = int(min(pg.call('Page.getLayoutMetrics')['cssContentSize']['height'], st['tall']))
                        pg.call('Emulation.setDeviceMetricsOverride', {'width': width, 'height': max(tall, 900), 'deviceScaleFactor': 1, 'mobile': width < 700})
                        pg.pump(0.5)
                        tall = int(min(pg.call('Page.getLayoutMetrics')['cssContentSize']['height'], st['tall']))
                        opts.update({'clip': {'x': 0, 'y': 0, 'width': width, 'height': tall, 'scale': 1}})
                    if not failed:
                        img = pg.call('Page.captureScreenshot', opts)
                        open(os.path.join(shots, st['shot'] + '.webp'), 'wb').write(base64.b64decode(img['data']))
                    if st.get('tall'):
                        pg.call('Emulation.setDeviceMetricsOverride', {'width': width, 'height': 900, 'deviceScaleFactor': 1, 'mobile': width < 700})
                        pg.pump(0.3)
                elif os.environ.get('MB_UI_FULL') or st.get('full'):
                    # The whole page, not only the window, in pieces one
                    # window tall (for reviews): name-1.png, name-2.png, ...
                    tall = min(pg.call('Page.getLayoutMetrics')['cssContentSize']['height'], 12000)
                    for i, y in enumerate(range(0, int(tall), 900)):
                        img = pg.call('Page.captureScreenshot', {'format': 'png', 'captureBeyondViewport': True,
                                      'clip': {'x': 0, 'y': y, 'width': width, 'height': min(900, tall - y), 'scale': 1}})
                        open('%s-%d.png' % (name, i + 1), 'wb').write(base64.b64decode(img['data']))
                else:
                    img = pg.call('Page.captureScreenshot', {'format': 'png'})
                    open(name + '.png', 'wb').write(base64.b64decode(img['data']))
            if not failed and pg.errors:
                failed = 'browser errors:\n  ' + '\n  '.join(pg.errors)
            if failed:
                print('FAILED at step %s\n%s' % (label, failed), flush=True)
                return 1
            print('ok', label, flush=True)
        return 0
    finally:
        pg.close()


if __name__ == '__main__':
    sys.exit(main())
