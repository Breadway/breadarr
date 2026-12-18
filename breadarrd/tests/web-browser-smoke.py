"""Headless smoke tests for the served web views with disposable local fixtures."""

import argparse
import base64
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import tempfile
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.request import urlopen
import websocket

parser = argparse.ArgumentParser(description='Exercise the embedded web UI against a disposable daemon.')
parser.add_argument('daemon', type=Path, help='Path to a locally built breadarrd')
parser.add_argument('output', type=Path, help='Directory for captured PNG frames')
options = parser.parse_args()
out = options.output.resolve()
out.mkdir(parents=True, exist_ok=True)
tmp = Path(tempfile.mkdtemp(prefix='arr-62-run-', dir=out))
(tmp / 'config/breadarr').mkdir(parents=True)
token = secrets.token_hex(24)

class Jellyfin(BaseHTTPRequestHandler):
    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if self.path != '/Users/AuthenticateByName' or data.get('Pw') != 'fixture-password':
            self.send_error(401)
            return
        body = json.dumps({'User': {'Id': 'fixture-viewer', 'Name': data['Username'], 'Policy': {'IsAdministrator': False}}}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_):
        pass

jelly = ThreadingHTTPServer(('127.0.0.1', 0), Jellyfin)
Thread(target=jelly.serve_forever, daemon=True).start()
with socket.socket() as sock:
    sock.bind(('127.0.0.1', 0))
    port = sock.getsockname()[1]
origin = f'http://127.0.0.1:{port}'
(tmp / 'config/breadarr/breadarrd.toml').write_text(f'''
[daemon]
listen_addr = "127.0.0.1:{port}"
api_token = "{token}"
db_path = "{tmp}/fixture.sqlite"
model_dir = "{tmp}/models"
[web]
enabled = true
jellyfin_watch_url = "https://jellyfin.example.com/web/"
[jellyfin]
base_url = "http://127.0.0.1:{jelly.server_port}"
[library]
default_root_folder = "{tmp}/series"
movies_root_folder = "{tmp}/films"
''')

def until(fn):
    for _ in range(120):
        try:
            result = fn()
            if result: return result
        except (ConnectionError, OSError):
            pass
        time.sleep(.075)
    raise AssertionError('Condition never became true')

catalog = [
    {'kind': 'series', 'external_id': '8202', 'title': 'Glass Seasons', 'year': 2025, 'poster_url': 'https://artworks.thetvdb.com/banners/glass.jpg', 'overview': 'A team works through a long winter.'},
    {'kind': 'movie', 'external_id': '8203', 'title': 'Distant Harbour', 'year': 2024, 'poster_url': 'https://image.tmdb.org/t/p/w342/harbour.jpg', 'overview': 'A family returns to the coast.'},
    {'kind': 'movie', 'external_id': '8204', 'title': 'Missing Artwork', 'year': 2023},
]
seasons = [
    {'season_number': 1, 'episode_count': 8, 'first_air_date': '2024-01-01'},
    {'season_number': 2, 'episode_count': 10, 'first_air_date': '2025-01-01'},
    {'season_number': 3, 'episode_count': 5, 'first_air_date': '2099-01-01'},
]
candidates = [
    {'raw_title': 'Example rejected', 'score': 50, 'rejected_reason': 'Resolution below profile', 'source_name': 'Fixture source'},
    {'raw_title': 'Example low score', 'score': 6, 'source_name': 'Fixture source', 'resolution': 1080},
    {'raw_title': 'Example high score', 'score': 10, 'source_name': 'Fixture source', 'resolution': 2160},
]

log = (tmp / 'daemon.log').open('w')
daemon = subprocess.Popen([str(options.daemon.resolve())], env={**os.environ, 'XDG_CONFIG_HOME': str(tmp / 'config')}, stdout=log, stderr=log)
browser = None
try:
    until(lambda: urlopen(origin + '/health', timeout=2).status == 200)
    with sqlite3.connect(tmp / 'fixture.sqlite') as conn:
        conn.executescript('''
          INSERT INTO media_item(id,kind,title,year,monitored,quality_profile_id,root_folder,poster_url,overview) VALUES
            (101,'series','Northern Signal',2025,1,1,'/fixture/series','https://artworks.thetvdb.com/banners/north.jpg','The crew traces an unexpected signal.'),
            (102,'movie','Coastal Flight',2024,1,2,'/fixture/films','https://image.tmdb.org/t/p/w342/coast.jpg','A pilot heads for the sea.'),
            (103,'movie','Empty Reel',2023,1,2,'/fixture/films',NULL,NULL);
          INSERT INTO episode(id,media_item_id,season_number,episode_number,title,air_date,monitored,has_file) VALUES
            (109,101,0,1,'Special',date('now','-2 day'),0,0),
            (110,101,1,1,'Pilot',date('now','-3 day'),1,1),
            (111,101,2,1,'Night Shift',date('now'),1,0),
            (112,101,2,2,'Signal',date('now','+3 day'),0,0);
          INSERT INTO episode_file(id,media_item_id,episode_id,path,size_bytes) VALUES(101,102,NULL,'/fixture/film.mkv',10000);
          INSERT INTO media_file_probe(episode_file_id,probed_at,probe_size_bytes,probe_mtime,flag_under_quality,width,height) VALUES
            (101,datetime('now'),10000,1,1,1280,720);
          INSERT INTO source(id,name,kind,base_url,enabled) VALUES(101,'Fixture source','rss','https://example.invalid',0);
          INSERT INTO release(id,media_item_id,episode_id,raw_title,source_id,guid,score,status,grabbed_at) VALUES
            (101,101,111,'Northern.Signal.S02E01.1080p',101,'fixture-1',9.1,'grabbed',datetime('now','-50 hour')),
            (102,102,NULL,'Coastal.Flight.2160p',101,'fixture-2',10.2,'imported',datetime('now','-1 day'));
          INSERT INTO review_queue(id,raw_release_title,candidate_media_item_id,confidence,source_id,created_at) VALUES
            (101,'Northern.Sig.S02E02.1080p',101,0.72,101,datetime('now'));
          INSERT INTO media_request(id,username,kind,external_id,title,scope,status,media_item_id,created_at,updated_at,poster_url) VALUES
            (101,'viewer','series','8101','Northern Signal','Season 2','downloading',101,datetime('now','-1 day'),datetime('now'),'https://artworks.thetvdb.com/banners/north.jpg'),
            (102,'viewer','movie','8102','Coastal Flight','Movie','available',102,datetime('now','-2 day'),datetime('now'),'https://image.tmdb.org/t/p/w342/coast.jpg'),
            (103,'neighbour','movie','8103','Winding Road','Movie','pending',NULL,datetime('now','-3 day'),datetime('now'),NULL);
        ''')
    browser = subprocess.Popen(['chromium', '--headless=new', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run', '--disable-background-networking', '--remote-debugging-port=0', '--remote-allow-origins=*', f'--user-data-dir={tmp}/chromium', 'about:blank'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    debug_port = int(until(lambda: (tmp / 'chromium/DevToolsActivePort').read_text()).splitlines()[0])
    pages = json.load(urlopen(f'http://127.0.0.1:{debug_port}/json'))
    ws = websocket.create_connection(next(p['webSocketDebuggerUrl'] for p in pages if p['type'] == 'page'), timeout=12)
    seq = 0
    events = []
    overrides = []
    def send(method, **params):
        global seq
        seq += 1
        ws.send(json.dumps({'id': seq, 'method': method, 'params': params}))
        return seq
    def paused(p):
        from urllib.parse import urlsplit, parse_qs
        url = urlsplit(p['request']['url'])
        req = p['requestId']
        if url.netloc in ('image.tmdb.org', 'artworks.thetvdb.com'):
            send('Fetch.failRequest', requestId=req, errorReason='Failed')
            return
        method = p['request']['method']
        fixture = None
        if url.path == '/portal/search': fixture = catalog
        if url.path == '/portal/seasons': fixture = seasons
        if url.path == '/search':
            kind = parse_qs(url.query)['kind'][0]
            fixture = [dict(r) for r in catalog if r['kind'] == kind]
        if url.path.endswith('/candidates') and method == 'GET': fixture = candidates
        if fixture is None:
            send('Fetch.continueRequest', requestId=req)
            return
        overrides.append(url.path)
        send('Fetch.fulfillRequest', requestId=req, responseCode=200, responseHeaders=[{'name': 'Content-Type', 'value': 'application/json'}], body=base64.b64encode(json.dumps(fixture).encode()).decode())
    def cmd(method, **params):
        current = send(method, **params)
        while True:
            msg = json.loads(ws.recv())
            if msg.get('method') == 'Fetch.requestPaused': paused(msg['params'])
            elif msg.get('method') == 'Runtime.exceptionThrown': events.append(msg)
            if msg.get('id') == current:
                assert 'error' not in msg, msg.get('error')
                return msg.get('result', {})
    def ev(js):
        result = cmd('Runtime.evaluate', expression=js, awaitPromise=True, returnByValue=True)
        if 'exceptionDetails' in result:
            raise AssertionError(result.get('result', {}).get('description'))
        return result.get('result', {}).get('value')
    def expect(js):
        assert ev(js) is True, js
    def wait(js):
        try: until(lambda: ev(js))
        except AssertionError: raise AssertionError(js) from None
    def click(selector):
        ev(f'document.querySelector({json.dumps(selector)}).click(); void 0')
    def goto(path, marker):
        cmd('Page.navigate', url=origin + path)
        wait(marker)
    def shot(name):
        data = cmd('Page.captureScreenshot', format='png')['data']
        (out / (name + '.png')).write_bytes(base64.b64decode(data))
    def key(key, code=None, mods=0):
        for kind in ['keyDown', 'keyUp']:
            cmd('Input.dispatchKeyEvent', type=kind, key=key, code=code or key, modifiers=mods)
    checks = []
    def check(name, expr):
        expect(expr)
        checks.append(name)
    cmd('Runtime.enable')
    cmd('Page.enable')
    cmd('Fetch.enable', patterns=[{'urlPattern': origin+'/*'}, {'urlPattern':'https://image.tmdb.org/*'}, {'urlPattern':'https://artworks.thetvdb.com/*'}])
    cmd('Emulation.setDeviceMetricsOverride', width=1160, height=800, deviceScaleFactor=1, mobile=False)
    goto('/', "!!document.querySelector('#login-user')")
    check('signed out no admin', '!document.querySelector(`a[href="/admin"]`)')
    shot('01-login')
    ev("document.querySelector('#login-user').value='viewer'; document.querySelector('#login-pass').value='fixture-password'; void 0")
    click('#login-btn')
    wait("document.body.innerText.includes('Northern Signal')")
    check('household no admin and no raw release', "!document.querySelector(`a[href='/admin']`) && !document.body.innerText.includes('Northern.Signal.S02E01')")
    check('ready links only to the configured Jellyfin page', "document.querySelector('.request-card a').href === 'https://jellyfin.example.com/web/'")
    shot('02-my-requests')
    click('#portal-tab-discover')
    ev("let input = document.querySelector('#discover-search'); input.value='glass'; input.dispatchEvent(new Event('input')); void 0")
    wait("document.querySelectorAll('.catalog-card').length === 3")
    check('poster grid and fallbacks', "document.querySelectorAll('.catalog-poster').length === 3 && getComputedStyle(document.querySelector('.catalog-grid')).display === 'grid'")
    shot('03-discover')
    click('#catalog-kind-series')
    check('discover type filter', "document.querySelectorAll('.catalog-card').length === 1")
    click('.catalog-card button')
    wait("!!document.querySelector('#request-season-2')")
    check('real policy defaults to latest aired', "document.querySelector('#request-season-2').checked && !document.querySelector('#request-season-1').checked && !document.querySelector('#request-season-3').checked")
    ev("document.querySelector('#req-note').value='Audio preference'; void 0")
    click('#request-season-1')
    check('season changes preserve note and recalculate episodes', "document.querySelector('#req-note').value === 'Audio preference' && document.querySelector('#req-modal-body').innerText.includes('18 episodes')")
    shot('17-request-modal')
    click('#req-submit')
    wait("location.hash === '#/requests' && document.body.innerText.includes('Glass Seasons')")
    check('real request POST returns selected seasons', "document.body.innerText.includes('Seasons 1, 2')")
    click('#portal-tab-shared')
    wait("location.hash === '#/feed' && !!document.querySelector('.feed-row')")
    shot('04-feed')
    ev('history.back(); void 0')
    wait("location.hash === '#/requests'")
    ev('history.forward(); void 0')
    wait("location.hash === '#/feed'")
    cmd('Page.reload')
    wait("location.hash === '#/feed' && !!document.querySelector('.feed-row')")
    check('feed back forward reload', "document.querySelector('#portal-tab-shared').getAttribute('aria-selected') === 'true'")
    cmd('Emulation.setDeviceMetricsOverride', width=390, height=844, deviceScaleFactor=1, mobile=True)
    cmd('Emulation.setTouchEmulationEnabled', enabled=True)
    click('#portal-tab-requests')
    check('phone fixed nav and no overflow', "Math.abs(document.querySelector('.portal-nav').getBoundingClientRect().bottom - innerHeight) <= 1 && document.querySelector('.portal-header').offsetHeight < 75 && document.documentElement.scrollWidth === innerWidth")
    shot('18-portal-phone')
    click('#portal-account-btn')
    check('phone account control opens settings', "document.activeElement.id === 'portal-sign-out' && document.querySelector('#portal-account-btn').getAttribute('aria-expanded') === 'true'")
    key('Escape')
    check('phone account closes on Escape', "document.activeElement.id === 'portal-account-btn' && document.querySelector('#portal-account-btn').getAttribute('aria-expanded') === 'false'")
    cmd('Emulation.setTouchEmulationEnabled', enabled=False)
    cmd('Emulation.setDeviceMetricsOverride', width=1160, height=800, deviceScaleFactor=1, mobile=False)
    goto('/admin', "!!document.querySelector('#auth-banner') && !document.querySelector('#auth-banner').hidden")
    click('#auth-banner button')
    check('auth dialog receives focus', "document.activeElement.id === 'auth-token-input' && document.querySelector('.app-shell').inert")
    ev(f'document.querySelector("#auth-token-input").value={json.dumps(token)}; void 0')
    click('#auth-modal .suggested-action')
    wait("document.body.innerText.includes('Northern Signal')")
    check('monitored completeness and missing movie', "document.body.innerText.includes('1 of 2 monitored episodes') && document.body.innerText.includes('Not on disk')")
    check('visible knob measures 16px with 16px travel', "(() => { const k = document.querySelector('.switch.checked .switch-knob'); return k.offsetWidth === 16 && k.offsetHeight === 16 && new DOMMatrixReadOnly(getComputedStyle(k).transform).m41 === 16; })()")
    shot('05-library')
    ev("document.querySelector('[aria-label=\"Monitored for Northern Signal\"]').click(); void 0")
    wait("document.querySelector('[aria-label=\"Monitored for Northern Signal\"]').getAttribute('aria-checked') === 'false'")
    check('real monitor mutation', "[...document.querySelectorAll('.library-row')].find(r => r.innerText.includes('Northern Signal')).innerText.includes('Not monitored')")
    click('[aria-label="Open Northern Signal details"]')
    wait("location.hash === '#/library/101' && document.querySelector('details.season-card')?.id === 'season-2'")
    shot('06-series')
    cmd('Page.reload')
    wait("!!document.querySelector('.detail-hero')")
    check('series deep link reload', "document.querySelector('.detail-hero').innerText.includes('Northern Signal')")
    ev('history.back(); void 0')
    wait("location.hash === '#/library' && !!document.querySelector('[aria-label=\"Open Coastal Flight details\"]')")
    click('[aria-label="Open Coastal Flight details"]')
    wait("document.querySelector('.detail-hero')?.innerText.includes('Coastal Flight')")
    check('film detail file status', "document.body.innerText.includes('File on disk')")
    shot('07-film')
    for tab, marker, frame in [
        ('add', "!!document.querySelector('#add-search-input')", '08-add'),
        ('requests', "document.body.innerText.includes('Winding Road')", '09-admin-requests'),
        ('calendar', "!!document.querySelector('.calendar-row')", '10-calendar'),
        ('review', "!!document.querySelector('.review-item')", '11-review'),
        ('stuck', "!!document.querySelector('.stuck-item')", '12-stuck'),
        ('history', "!!document.querySelector('.history-item')", '13-history'),
        ('health', "!!document.querySelector('.cycle-card')", '14-health'),
        ('profiles', "!!document.querySelector('[data-open-profile]')", '15-profiles'),
    ]:
        click('#nav-tab-' + tab)
        wait(marker)
        if tab == 'add':
            ev("document.querySelector('#add-search-input').value='harbour'; document.querySelector('#add-search-input').dispatchEvent(new Event('input')); void 0")
            wait("document.querySelectorAll('.catalog-card').length === 3")
            cmd('Page.reload')
            wait("document.querySelectorAll('.catalog-card').length === 3")
            check('add search restores after reload', "document.querySelector('#add-search-input').value === 'harbour'")
        if tab == 'requests':
            shot(frame)
            check('decisions ordered first', "document.querySelector('.admin-request-item').innerText.includes('Waiting') || !!document.querySelector('.admin-request-item button.suggested-action')")
            ev("[...document.querySelectorAll('.admin-request-item')].find(row => row.innerText.includes('Winding Road')).querySelector('button.suggested-action').click(); void 0")
            wait("[...document.querySelectorAll('.admin-request-item')].find(row => row.innerText.includes('Winding Road'))?.innerText.includes('Approved')")
            checks.append('real movie approval succeeds')
            continue
        if tab == 'review':
            shot(frame)
            click('.review-item button.destructive-action')
            wait("!document.querySelector('.review-item')")
            check('real review reject mutation', "document.body.innerText.includes('Review queue is empty')")
            continue
        if tab == 'stuck':
            shot(frame)
            click('.stuck-item button.suggested-action')
            wait("document.querySelectorAll('.candidate-item').length === 2")
            check('candidate sorted and gate hidden', "location.hash === '#/stuck' && document.querySelector('.candidate-item').innerText.includes('Example high score') && !document.querySelector('#candidates-body').innerText.includes('Example rejected')")
            click('#toggle-rejected')
            check('explicit override appears', "document.querySelectorAll('.candidate-item').length === 3 && document.querySelector('#candidates-body').innerText.includes('Grab anyway')")
            shot('16-candidates')
            click('#candidates-modal .modal-close')
            check('candidate closes and restores scope', "!document.querySelector('.app-shell').inert && location.hash === '#/stuck'")
            continue
        if tab == 'profiles':
            click('[data-open-profile]')
            wait("!!document.querySelector('.weight-row')")
            ev("const weight = document.querySelector('.weight-row input[type=range]'); weight.value=4; weight.dispatchEvent(new Event('input')); void 0")
            check('profile edit dirty and preview changes', "document.querySelector('.profile-dirty-pill').offsetHeight > 0 && !document.querySelector('#profile-save-btn').disabled && !document.querySelector('#profile-preview').innerText.includes('NaN')")
            shot(frame)
            click('#profile-save-btn')
            wait("document.querySelector('#profile-save-btn').disabled && document.querySelector('.profile-dirty-pill').offsetHeight === 0")
            check('real profile save clears dirty state', "document.querySelector('.profile-dirty-pill').offsetHeight === 0")
            continue
        shot(frame)
    cmd('Emulation.setDeviceMetricsOverride', width=390, height=844, deviceScaleFactor=1, mobile=True)
    cmd('Emulation.setTouchEmulationEnabled', enabled=True)
    check('admin phone shell fits', "document.querySelector('.app-shell').getBoundingClientRect().height === innerHeight && document.documentElement.scrollWidth === innerWidth && getComputedStyle(document.querySelector('#daemon-pill')).display === 'none'")
    shot('19-admin-phone')
    assert not events, [e['params']['exceptionDetails'].get('text') for e in events]
    with sqlite3.connect(tmp / 'fixture.sqlite') as conn:
        assert conn.execute("SELECT season_numbers, poster_url FROM media_request WHERE title='Glass Seasons'").fetchone() == ('1,2', catalog[0]['poster_url'])
        assert conn.execute('SELECT status FROM review_queue WHERE id=101').fetchone() == ('rejected',)
        assert conn.execute("SELECT status FROM media_request WHERE title='Winding Road'").fetchone() == ('approved',)
        checks.extend(['request row season and poster persisted', 'review row rejected', 'approval row persisted'])
    print(f'{len(checks)} browser checks passed. {len(list(out.glob("*.png")))} frames captured.')
    print('Fixture HTTP overrides: ' + ', '.join(sorted(set(overrides))))
finally:
    for proc in [browser, daemon]:
        if proc and proc.poll() is None:
            proc.terminate()
            try: proc.wait(timeout=5)
            except subprocess.TimeoutExpired: pass
    jelly.server_close()
    log.close()
    (tmp / 'config/breadarr/breadarrd.toml').unlink()
