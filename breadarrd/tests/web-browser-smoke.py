"""Headless smoke tests for the served web UI with disposable local fixtures.

Requires a built breadarrd, Chromium, websocket-client, and the title matcher
model cache (by default ~/.cache/breadarr/models/all-MiniLM-L6-v2 or the
BREADARR_SMOKE_MODEL_DIR override). Fixture HTTP endpoints stand in for
Jellyfin, qBittorrent, and the TPB search API. Catalog search, seasons, and
artwork are served locally in the browser session.
"""

import argparse
import base64
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import struct
import subprocess
import tempfile
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import parse_qs, urlsplit
from urllib.request import urlopen
import zlib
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


def tiny_png():
    def chunk(kind, data):
        body = kind + data
        return struct.pack('>I', len(data)) + body + struct.pack('>I', zlib.crc32(body) & 0xffffffff)
    header = struct.pack('>IIBBBBB', 1, 1, 8, 6, 0, 0, 0)
    pixels = zlib.compress(b'\x00\xf0\xa8\x4e\xff')
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', header) + chunk(b'IDAT', pixels) + chunk(b'IEND', b'')


PNG_B64 = base64.b64encode(tiny_png()).decode()


class Jellyfin(BaseHTTPRequestHandler):
    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if self.path != '/Users/AuthenticateByName' or data.get('Pw') != 'fixture-password':
            self.send_error(401)
            return
        body = json.dumps({
            'User': {'Id': 'fixture-viewer', 'Name': data['Username'], 'Policy': {'IsAdministrator': False}},
        }).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


qbit_adds = []
tpb_queries = []


class Upstream(BaseHTTPRequestHandler):
    def respond(self, code, body, content_type='application/json'):
        self.send_response(code)
        self.send_header('Content-Type', content_type)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urlsplit(self.path)
        if parsed.path == '/api/v2/torrents/info':
            self.respond(200, b'[]')
            return
        if parsed.path == '/q.php':
            query = parse_qs(parsed.query).get('q', [''])[0]
            tpb_queries.append(query)
            override_target = 'S03' in query
            episode = 'S03E01' if override_target else 'S02E01'
            accepted_hash = ('4' if override_target else '1') * 40
            alt_hash = ('7' if override_target else '6') * 40
            rejected_hash = ('5' if override_target else '2') * 40
            results = [
                {'id': '301', 'name': f'Northern.Signal.{episode}.1080p.WEB-DL.DDP5.1.H.264-FIXTURE',
                 'info_hash': accepted_hash, 'seeders': '60', 'leechers': '4', 'size': '2000000000'},
                {'id': '302', 'name': f'Northern.Signal.{episode}.1080p.WEBRip.H264-FIXTURE',
                 'info_hash': alt_hash, 'seeders': '12', 'leechers': '2', 'size': '2000000000'},
                {'id': '303', 'name': f'Northern.Signal.{episode}.720p.WEB-DL.H.264-FIXTURE',
                 'info_hash': rejected_hash, 'seeders': '20', 'leechers': '2', 'size': '800000000'},
            ]
            self.respond(200, json.dumps(results).encode())
            return
        self.send_error(404)

    def do_POST(self):
        length = int(self.headers.get('Content-Length', '0') or 0)
        body = self.rfile.read(length) if length else b''
        path = urlsplit(self.path).path
        if path == '/api/v2/auth/login':
            self.respond(200, b'Ok.', 'text/plain')
        elif path == '/api/v2/torrents/add':
            qbit_adds.append(body.decode('utf-8', 'replace'))
            self.respond(200, json.dumps({'success_count': 1, 'failure_count': 0, 'pending_count': 0}).encode())
        elif path == '/api/v2/torrents/delete':
            self.respond(200, b'Ok.', 'text/plain')
        else:
            self.send_error(404)

    def log_message(self, *_):
        pass


def start_server(handler):
    server = ThreadingHTTPServer(('127.0.0.1', 0), handler)
    Thread(target=server.serve_forever, daemon=True).start()
    return server


jelly = start_server(Jellyfin)
upstream = start_server(Upstream)
with socket.socket() as sock:
    sock.bind(('127.0.0.1', 0))
    port = sock.getsockname()[1]
origin = f'http://127.0.0.1:{port}'
model_cache = Path(os.environ.get(
    'BREADARR_SMOKE_MODEL_DIR',
    Path.home() / '.cache/breadarr/models/all-MiniLM-L6-v2',
))
model_dir = model_cache if (model_cache / 'model.onnx').is_file() and (model_cache / 'tokenizer.json').is_file() else tmp / 'models'
(tmp / 'config/breadarr/breadarrd.toml').write_text(f'''
[daemon]
listen_addr = "127.0.0.1:{port}"
api_token = "{token}"
db_path = "{tmp}/fixture.sqlite"
model_dir = "{model_dir}"
[web]
enabled = true
jellyfin_watch_url = "https://jellyfin.example.com/web/"
[jellyfin]
base_url = "http://127.0.0.1:{jelly.server_port}"
[qbit]
base_url = "http://127.0.0.1:{upstream.server_port}"
[sources]
tpb_api_url = "http://127.0.0.1:{upstream.server_port}/q.php"
grab_enabled = false
search_enabled = false
upgrade_enabled = false
grab_poll_interval_secs = 3600
search_poll_interval_secs = 3600
import_poll_interval_secs = 3600
upgrade_poll_interval_secs = 3600
[library]
default_root_folder = "{tmp}/series"
movies_root_folder = "{tmp}/films"
''')


def until(fn):
    for _ in range(500):
        try:
            result = fn()
            if result:
                return result
        except (ConnectionError, OSError):
            pass
        time.sleep(.075)
    raise AssertionError('Condition never became true')


catalog = [
    {'kind': 'series', 'external_id': '8202', 'title': 'Glass Seasons', 'year': 2025,
     'poster_url': 'https://artworks.thetvdb.com/banners/glass.jpg', 'overview': 'A team works through a long winter.'},
    {'kind': 'movie', 'external_id': '8203', 'title': 'Distant Harbour', 'year': 2024,
     'poster_url': 'https://image.tmdb.org/t/p/w342/harbour.jpg', 'overview': 'A family returns to the coast.'},
    {'kind': 'movie', 'external_id': '8204', 'title': 'Missing Artwork', 'year': 2023},
    {'kind': 'movie', 'external_id': '8205', 'title': 'Poster Film', 'year': 2022,
     'poster_url': 'https://image.tmdb.org/t/p/w342/poster-film.jpg', 'overview': 'An original film added from the catalogue.'},
]
seasons = [
    {'season_number': 1, 'episode_count': 8, 'first_air_date': '2024-01-01'},
    {'season_number': 2, 'episode_count': 10, 'first_air_date': '2025-01-01'},
    {'season_number': 3, 'episode_count': 5, 'first_air_date': '2099-01-01'},
]

log = (tmp / 'daemon.log').open('w')
daemon = subprocess.Popen(
    [str(options.daemon.resolve())],
    env={**os.environ, 'XDG_CONFIG_HOME': str(tmp / 'config')},
    stdout=log, stderr=log,
)
browser = None
try:
    until(lambda: urlopen(origin + '/health', timeout=2).status == 200)
    with sqlite3.connect(tmp / 'fixture.sqlite') as conn:
        conn.executescript(f'''
          INSERT INTO media_item(id,kind,title,year,monitored,quality_profile_id,root_folder,poster_url,overview) VALUES
            (101,'series','Northern Signal',2025,1,1,'/fixture/series','https://artworks.thetvdb.com/banners/north.jpg','The crew traces an unexpected signal.'),
            (102,'movie','Coastal Flight',2024,1,2,'/fixture/films','https://image.tmdb.org/t/p/w342/coast.jpg','A pilot heads for the sea.'),
            (103,'movie','Empty Reel',2023,1,2,'/fixture/films',NULL,NULL),
            (104,'series','Signal Lost',2024,1,1,'/fixture/series',NULL,NULL);
          INSERT INTO episode(id,media_item_id,season_number,episode_number,title,air_date,monitored,has_file) VALUES
            (109,101,0,1,'Special',date('now','-2 day'),0,0),
            (110,101,1,1,'Pilot',date('now','-3 day'),1,1),
            (111,101,2,1,'Night Shift',date('now'),1,0),
            (112,101,2,2,'Signal',date('now','+3 day'),0,0),
            (113,101,3,1,'After Hours',date('now'),1,0),
            (115,104,1,1,'Lost Transmission',date('now'),1,0);
          INSERT INTO episode_file(id,media_item_id,episode_id,path,size_bytes) VALUES(101,102,NULL,'/fixture/film.mkv',10000);
          INSERT INTO media_file_probe(episode_file_id,probed_at,probe_size_bytes,probe_mtime,flag_under_quality,width,height) VALUES
            (101,datetime('now'),10000,1,1,1280,720);
          INSERT INTO source(id,name,kind,base_url,enabled) VALUES(101,'Fixture source','rss','https://example.invalid',0);
          INSERT INTO release(id,media_item_id,episode_id,raw_title,source_id,guid,score,status,grabbed_at) VALUES
            (101,104,115,'Signal.Lost.S01E01.1080p.WEB-DL',101,'fixture-1',9.1,'grabbed',datetime('now','-50 hour')),
            (102,102,NULL,'Coastal.Flight.2160p',101,'fixture-2',10.2,'imported',datetime('now','-1 day'));
          INSERT INTO search_state(media_item_id,episode_id,last_searched_at,search_count,last_result) VALUES
            (101,111,datetime('now','-1 hour'),7,'no_results'),
            (101,113,datetime('now','-2 hour'),8,'no_results');
          INSERT INTO review_queue(id,raw_release_title,candidate_media_item_id,confidence,link,source_id,created_at) VALUES
            (101,'Northern.Sig.S02E02.1080p',101,0.72,NULL,101,datetime('now','-1 hour')),
            (102,'Empty.Reel.2023.1080p.WEB-DL.DDP5.1.H.264-FIXTURE',103,0.93,'magnet:?xt=urn:btih:{'3' * 40}&dn=Empty.Reel.2023.1080p',101,datetime('now'));
          INSERT INTO media_request(id,username,kind,external_id,title,scope,status,media_item_id,created_at,updated_at,poster_url,overview) VALUES
            (101,'viewer','series','8101','Northern Signal','Season 2','downloading',101,datetime('now','-1 day'),datetime('now'),'https://artworks.thetvdb.com/banners/north.jpg','The crew traces an unexpected signal.'),
            (102,'viewer','movie','8102','Coastal Flight','Movie','available',102,datetime('now','-2 day'),datetime('now'),'https://image.tmdb.org/t/p/w342/coast.jpg','A pilot heads for the sea.'),
            (103,'neighbour','movie','8103','Winding Road','Movie','pending',NULL,datetime('now','-3 day'),datetime('now'),NULL,NULL);
        ''')
    browser = subprocess.Popen([
        'chromium', '--headless=new', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run',
        '--disable-background-networking', '--remote-debugging-port=0', '--remote-allow-origins=*',
        f'--user-data-dir={tmp}/chromium', 'about:blank',
    ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    debug_port = int(until(lambda: (tmp / 'chromium/DevToolsActivePort').read_text()).splitlines()[0])
    pages = json.load(urlopen(f'http://127.0.0.1:{debug_port}/json'))
    ws = websocket.create_connection(next(p['webSocketDebuggerUrl'] for p in pages if p['type'] == 'page'), timeout=20)
    seq = 0
    events = []
    overrides = []
    image_requests = []

    def send(method, **params):
        global seq
        seq += 1
        ws.send(json.dumps({'id': seq, 'method': method, 'params': params}))
        return seq

    def paused(p):
        url = urlsplit(p['request']['url'])
        req = p['requestId']
        if url.netloc in ('image.tmdb.org', 'artworks.thetvdb.com', 'thetvdb.com'):
            image_requests.append(url.path)
            send('Fetch.fulfillRequest', requestId=req, responseCode=200,
                 responseHeaders=[{'name': 'Content-Type', 'value': 'image/png'}], body=PNG_B64)
            return
        method = p['request']['method']
        fixture = None
        if url.path == '/portal/search':
            fixture = catalog
        if url.path == '/portal/seasons':
            fixture = seasons
        if url.path == '/search':
            kind = parse_qs(url.query)['kind'][0]
            fixture = [dict(r) for r in catalog if r['kind'] == kind]
        if fixture is None:
            send('Fetch.continueRequest', requestId=req)
            return
        overrides.append(url.path)
        send('Fetch.fulfillRequest', requestId=req, responseCode=200,
             responseHeaders=[{'name': 'Content-Type', 'value': 'application/json'}],
             body=base64.b64encode(json.dumps(fixture).encode()).decode())

    def cmd(method, **params):
        current = send(method, **params)
        while True:
            msg = json.loads(ws.recv())
            if msg.get('method') == 'Fetch.requestPaused':
                paused(msg['params'])
            elif msg.get('method') == 'Runtime.exceptionThrown':
                events.append(msg)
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
        try:
            until(lambda: ev(js))
        except AssertionError:
            raise AssertionError(js) from None

    def click(selector):
        ev(f'document.querySelector({json.dumps(selector)}).click(); void 0')

    def goto(path, marker):
        cmd('Page.navigate', url=origin + path)
        wait(marker)

    def shot(name):
        data = cmd('Page.captureScreenshot', format='png')['data']
        (out / (name + '.png')).write_bytes(base64.b64decode(data))

    def key(key_name, code=None, mods=0):
        for kind in ['keyDown', 'keyUp']:
            cmd('Input.dispatchKeyEvent', type=kind, key=key_name, code=code or key_name, modifiers=mods)

    checks = []

    def check(name, expr):
        expect(expr)
        checks.append(name)

    cmd('Runtime.enable')
    cmd('Page.enable')
    cmd('Fetch.enable', patterns=[{'urlPattern': origin + '/*'}, {'urlPattern': 'https://image.tmdb.org/*'}, {'urlPattern': 'https://artworks.thetvdb.com/*'}, {'urlPattern': 'https://thetvdb.com/*'}])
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
    ev("(() => { const el = document.querySelector('#discover-search'); el.value='glass'; el.dispatchEvent(new Event('input')); })()")
    wait("document.querySelectorAll('.catalog-card').length === 4 && [...document.querySelectorAll('.catalog-card')].find(c => c.innerText.includes('Distant Harbour')).querySelector('img')?.naturalWidth === 1")
    check('poster grid and controlled artwork load', "document.querySelectorAll('.catalog-poster').length === 4 && [...document.querySelectorAll('.catalog-card')].find(c => c.innerText.includes('Distant Harbour')).querySelector('img')?.naturalWidth === 1")
    check('missing artwork uses fallback', "[...document.querySelectorAll('.catalog-card')].find(c => c.innerText.includes('Missing Artwork')).querySelector('.catalog-poster img') === null")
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
    click('#portal-tab-discover')
    click('#catalog-kind-all')
    ev("(() => { const el = document.querySelector('#discover-search'); el.value='harbour'; el.dispatchEvent(new Event('input')); })()")
    wait("document.querySelectorAll('.catalog-card').length === 4")
    ev("[...document.querySelectorAll('.catalog-card')].find(c => c.innerText.includes('Distant Harbour')).querySelector('button').click(); void 0")
    wait("!!document.querySelector('#req-modal-title')?.innerText.includes('Distant Harbour') && !!document.querySelector('.modal-backdrop.open')")
    shot('20-request-film-modal')
    click('#req-submit')
    wait("location.hash === '#/requests' && document.body.innerText.includes('Distant Harbour')")
    check('artwork-bearing request has poster', "[...document.querySelectorAll('.request-card')].find(c => c.innerText.includes('Distant Harbour')).querySelector('img')?.getAttribute('src') === 'https://image.tmdb.org/t/p/w342/harbour.jpg'")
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
    check('monitored completeness and missing movie', "document.body.innerText.includes('1 of 3 monitored episodes') && document.body.innerText.includes('Not on disk')")
    check('visible knob measures 16px with 16px travel', "(() => { const k = document.querySelector('.switch.checked .switch-knob'); return k.offsetWidth === 16 && k.offsetHeight === 16 && new DOMMatrixReadOnly(getComputedStyle(k).transform).m41 === 16; })()")
    shot('05-library')
    ev("document.querySelector('[aria-label=\"Monitored for Northern Signal\"]').click(); void 0")
    wait("document.querySelector('[aria-label=\"Monitored for Northern Signal\"]').getAttribute('aria-checked') === 'false'")
    check('real monitor mutation', "[...document.querySelectorAll('.library-row')].find(r => r.innerText.includes('Northern Signal')).innerText.includes('Not monitored')")
    ev("document.querySelector('[aria-label=\"Monitored for Northern Signal\"]').click(); void 0")
    wait("document.querySelector('[aria-label=\"Monitored for Northern Signal\"]').getAttribute('aria-checked') === 'true'")
    click('[aria-label="Open Northern Signal details"]')
    wait("location.hash === '#/library/101' && document.querySelector('details.season-card')?.id === 'season-3'")
    shot('06-series')
    cmd('Page.reload')
    wait("!!document.querySelector('.detail-hero')")
    check('series deep link reload', "document.querySelector('.detail-hero').innerText.includes('Northern Signal')")
    ev('history.back(); void 0')
    wait("location.hash === '#/library' && !!document.querySelector('[aria-label=\"Open Coastal Flight details\"]')")
    click('[aria-label="Open Coastal Flight details"]')
    wait("document.querySelector('.detail-hero')?.innerText.includes('Coastal Flight')")
    check('film detail file status and artwork', "document.body.innerText.includes('File on disk') && document.querySelector('.detail-hero img')?.naturalWidth === 1")
    shot('07-film')
    for tab, marker, frame in [
        ('add', "!!document.querySelector('#add-search-input')", '08-add'),
        ('requests', "document.body.innerText.includes('Distant Harbour')", '09-admin-requests'),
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
            ev("document.querySelector('#add-search-input').value='poster'; document.querySelector('#add-search-input').dispatchEvent(new Event('input')); void 0")
            wait("document.querySelectorAll('.catalog-card').length === 4")
            cmd('Page.reload')
            wait("document.querySelectorAll('.catalog-card').length === 4")
            check('add search restores after reload', "document.querySelector('#add-search-input').value === 'poster'")
            shot(frame)
            ev("[...document.querySelectorAll('.catalog-card')].find(c => c.innerText.includes('Poster Film')).querySelector('button').click(); void 0")
            wait("document.querySelector('#status-msg').innerText.includes('added Poster Film')")
            click('#nav-tab-library')
            wait("!!document.querySelector('[aria-label=\"Open Poster Film details\"]')")
            click('[aria-label="Open Poster Film details"]')
            wait("document.querySelector('.detail-hero')?.innerText.includes('Poster Film') && document.querySelector('.detail-hero img')?.naturalWidth === 1 && document.querySelector('.detail-hero').innerText.includes('An original film added from the catalogue.')")
            cmd('Page.reload')
            wait("document.querySelector('.detail-hero')?.innerText.includes('Poster Film') && document.querySelector('.detail-hero img')?.naturalWidth === 1")
            check('Add Media real route retains artwork and overview after reload', "document.querySelector('.detail-hero img').getAttribute('src') === 'https://image.tmdb.org/t/p/w342/poster-film.jpg'")
            continue
        if tab == 'requests':
            shot(frame)
            check('decisions ordered first', "document.querySelector('.admin-request-item').innerText.includes('Pending') || !!document.querySelector('.admin-request-item button.suggested-action')")
            ev("[...document.querySelectorAll('.admin-request-item')].find(row => row.innerText.includes('Distant Harbour')).querySelector('button.suggested-action').click(); void 0")
            wait("[...document.querySelectorAll('.admin-request-item')].find(row => row.innerText.includes('Distant Harbour'))?.innerText.includes('Approved')")
            check('real artwork-bearing request approval response', "[...document.querySelectorAll('.admin-request-item')].find(row => row.innerText.includes('Distant Harbour')).innerText.includes('Approved')")
            click('#nav-tab-library')
            wait("!!document.querySelector('[aria-label=\"Open Distant Harbour details\"]')")
            click('[aria-label="Open Distant Harbour details"]')
            wait("document.querySelector('.detail-hero')?.innerText.includes('Distant Harbour') && document.querySelector('.detail-hero img')?.naturalWidth === 1 && document.querySelector('.detail-hero').innerText.includes('A family returns to the coast.')")
            cmd('Page.reload')
            wait("document.querySelector('.detail-hero')?.innerText.includes('Distant Harbour') && document.querySelector('.detail-hero img')?.naturalWidth === 1")
            check('approved request artwork reaches library detail after reload', "document.querySelector('.detail-hero img').getAttribute('src') === 'https://image.tmdb.org/t/p/w342/harbour.jpg'")
            continue
        if tab == 'review':
            shot(frame)
            ev("[...document.querySelectorAll('.review-item')].find(row => row.innerText.includes('Empty Reel')).querySelector('button.suggested-action').click(); void 0")
            wait("![...document.querySelectorAll('.review-item')].some(row => row.innerText.includes('Empty Reel'))")
            check('positive review approval completes through daemon route', "[...document.querySelectorAll('.review-item')].length === 1")
            click('.review-item button.destructive-action')
            wait("!document.querySelector('.review-item')")
            check('real review reject mutation', "document.body.innerText.includes('Review queue is empty')")
            continue
        if tab == 'stuck':
            shot(frame)
            check('stuck rows use noninteractive containers with named buttons', "[...document.querySelectorAll('.stuck-item')].length === 3 && [...document.querySelectorAll('.stuck-item')].every(row => row.tagName === 'ARTICLE' && !row.hasAttribute('role') && !row.hasAttribute('tabindex')) && document.querySelectorAll('[role=\"button\"] button, button button, a button').length === 0")
            check('stalled row exposes separate named actions', "document.querySelector('#stuck-pick-stalled-101')?.getAttribute('aria-label').startsWith('Pick a release for Signal Lost S01E01') && document.querySelector('.stuck-item button[aria-label^=\"Open details for Signal Lost\"]') !== null")
            ev("document.getElementById('stuck-pick-maxed-101-111').focus(); void 0")
            click('#stuck-pick-maxed-101-111')
            wait("document.querySelectorAll('.candidate-item').length === 2")
            check('picker represents the approved recommendation and explanation', "document.querySelectorAll('.candidate-item.recommended').length === 1 && document.querySelector('.candidate-item.recommended .candidate-recommended')?.innerText === 'Recommended pick' && document.querySelector('.candidate-item.recommended .candidate-reason')?.innerText.includes('Highest score among accepted releases. Automatic searches may choose a different release.') && document.querySelector('.candidate-item.recommended').innerText.includes('S02E01.1080p.WEB-DL') && !document.querySelector('.candidate-item:not(.recommended)').innerText.includes('S02E01.1080p.WEB-DL')")
            check('picker trap starts with visible dialog controls', "(() => { const dialog = document.querySelector('#candidates-modal .modal'); const ctrls = [...dialog.querySelectorAll('button, input')].filter(el => !el.disabled && el.getClientRects().length); const last = ctrls.at(-1); last.focus(); return document.activeElement === last && ctrls.length > 2; })()")
            key('Tab')
            check('picker Tab wraps to first control', "document.activeElement === document.querySelector('#candidates-modal .modal').querySelectorAll('button, input')[0] || document.activeElement === [...document.querySelectorAll('#candidates-modal .modal button, #candidates-modal .modal input')].find(el => !el.disabled && el.getClientRects().length)")
            ev("(() => { const dialog = document.querySelector('#candidates-modal .modal'); const ctrls = [...dialog.querySelectorAll('button, input')].filter(el => !el.disabled && el.getClientRects().length); ctrls[0].focus(); return true; })()")
            key('Tab', mods=8)
            check('picker Shift+Tab wraps to last control', "(() => { const dialog = document.querySelector('#candidates-modal .modal'); const ctrls = [...dialog.querySelectorAll('button, input')].filter(el => !el.disabled && el.getClientRects().length); return document.activeElement === ctrls.at(-1) && ctrls.length > 2; })()")
            key('Escape')
            wait("!document.querySelector('#candidates-modal').classList.contains('open') && !document.querySelector('.app-shell').inert")
            check('picker Escape returns focus to initiating Pick release button', "document.activeElement.id === 'stuck-pick-maxed-101-111'")
            ev("document.getElementById('stuck-pick-maxed-101-111').focus(); void 0")
            click('#stuck-pick-maxed-101-111')
            wait("document.querySelectorAll('.candidate-item').length === 2")
            ev("document.querySelector('.candidate-item.recommended .btn.suggested-action').click(); void 0")
            wait("!document.querySelector('#candidates-modal').classList.contains('open') && !document.querySelector('#stuck-pick-maxed-101-111')")
            check('accepted candidate grab closes picker and updates stuck view', "document.querySelector('#stuck-pick-maxed-101-113') !== null")
            ev("document.getElementById('stuck-pick-maxed-101-113').focus(); void 0")
            click('#stuck-pick-maxed-101-113')
            wait("document.querySelectorAll('.candidate-item').length === 2")
            click('#toggle-rejected')
            wait("document.querySelectorAll('.candidate-item').length === 3")
            check('rejected release hidden until asked and labelled as override', "[...document.querySelectorAll('.candidate-item')].find(row => row.innerText.includes('720p')).innerText.includes('REJECTED: LowResolutionAlternativeExists') && [...document.querySelectorAll('.candidate-item')].find(row => row.innerText.includes('720p')).innerText.includes('Grab anyway')")
            check('direct rejected grab without override is refused by daemon route', "(async () => { const c = state.candidates.find(c => c.rejected_reason); const r = await fetch('/episode/113/candidates', { method: 'POST', headers: {'Authorization': 'Bearer ' + state.token, 'Content-Type': 'application/json'}, body: JSON.stringify({raw_title: c.raw_title, link: c.link, guid: c.guid, source_id: c.source_id, override_gate: false, rejected_reason: c.rejected_reason, seeders: c.seeders, size_bytes: c.size_bytes}) }); return r.status >= 400; })()")
            ev("[...document.querySelectorAll('.candidate-item')].find(row => row.innerText.includes('720p')).querySelector('button.destructive-action').click(); void 0")
            wait("document.activeElement.classList.contains('candidate-confirm')")
            check('gate override requires explicit confirmation', "document.querySelector('.candidate-confirm').innerText === 'Confirm Grab Anyway'")
            shot('16-candidates')
            click('.candidate-confirm')
            wait("!document.querySelector('#candidates-modal').classList.contains('open')")
            checks.append('gate override submitted through daemon route')
            continue
        if tab == 'history':
            ev("document.querySelector('[data-history-filter=\"downloading\"]').click(); void 0")
            wait("document.querySelectorAll('.history-item').length === 4")
            check('Downloading filter shows grabbed releases and hides imported', "[...document.querySelectorAll('.history-item')].every(row => row.innerText.includes('Downloading')) && [...document.querySelectorAll('.history-item')].some(row => row.innerText.includes('Northern.Signal.S02E01.1080p')) && [...document.querySelectorAll('.history-item')].some(row => row.innerText.includes('Empty.Reel.2023.1080p')) && !document.body.innerText.includes('Coastal.Flight.2160p')")
            shot(frame)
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
        assert conn.execute("SELECT poster_url, overview FROM media_request WHERE title='Distant Harbour'").fetchone() == (catalog[1]['poster_url'], catalog[1]['overview'])
        assert conn.execute("SELECT poster_url, overview FROM media_item WHERE title='Poster Film'").fetchone() == (catalog[3]['poster_url'], catalog[3]['overview'])
        assert conn.execute("SELECT poster_url, overview FROM media_item WHERE title='Distant Harbour'").fetchone() == (catalog[1]['poster_url'], catalog[1]['overview'])
        assert conn.execute('SELECT status FROM review_queue WHERE id=101').fetchone() == ('rejected',)
        assert conn.execute('SELECT status FROM review_queue WHERE id=102').fetchone() == ('approved',)
        assert conn.execute("SELECT status, torrent_hash FROM release WHERE media_item_id=103 AND raw_title LIKE 'Empty.Reel.2023%'").fetchone() == ('grabbed', '3' * 40)
        assert conn.execute("SELECT status, torrent_hash FROM release WHERE episode_id=111 AND raw_title LIKE '%S02E01.1080p.WEB-DL%'").fetchone() == ('grabbed', '1' * 40)
        assert conn.execute("SELECT status, torrent_hash FROM release WHERE episode_id=113 AND raw_title LIKE '%S03E01.720p%'").fetchone() == ('grabbed', '5' * 40)
        assert conn.execute("SELECT count(*) FROM release WHERE torrent_hash = ?", ('5' * 40,)).fetchone() == (1,)
        assert conn.execute("SELECT count(*) FROM event_history WHERE detail LIKE '%gate_override=LowResolutionAlternativeExists%'").fetchone() == (1,)
        checks.extend([
            'request rows, add, approval and artwork persisted',
            'review rejection and positive approval persisted',
            'candidate grabs, override and refused no-override persisted',
        ])
    assert any('1' * 40 in body for body in qbit_adds)
    assert any('5' * 40 in body for body in qbit_adds)
    assert any('3' * 40 in body for body in qbit_adds)
    assert {catalog[1]['poster_url'].split('/')[-1], catalog[3]['poster_url'].split('/')[-1]} <= {p.split('/')[-1] for p in image_requests}
    print(f'{len(checks)} browser checks passed. {len(list(out.glob("*.png")))} frames captured.')
    print('Browser fixture JSON overrides: ' + ', '.join(sorted(set(overrides))))
    print('Fixture daemon TPB queries: ' + ', '.join(sorted(set(tpb_queries))))
    print(f'Fixture qBittorrent add requests: {len(qbit_adds)}; controlled image responses: {len(image_requests)}')
finally:
    for proc in [browser, daemon]:
        if proc and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
    jelly.server_close()
    upstream.server_close()
    log.close()
    (tmp / 'config/breadarr/breadarrd.toml').unlink()
