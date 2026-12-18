"""Loopback-only syncserver smoke with synthetic messages and disposable sessions."""
import argparse
from contextlib import contextmanager
import asyncio
import datetime as dt
import json
import math
import os
from pathlib import Path
import secrets
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import websockets

CONFIG_TEMPLATE = Path(__file__).resolve().parents[1] / 'config/config.dev.json'

def request(base, path, *, token=None, body=None, device=None, want=200):
    assert base.startswith('http://127.0.0.1:')
    headers = {'Content-Type': 'application/json'}
    if token: headers['Authorization'] = f'Bearer {token}'
    if device: headers['X-Device-Id'] = device
    req = urllib.request.Request(base + path,
                                 None if body is None else json.dumps(body).encode(),
                                 headers=headers)
    # Disable system proxies and redirects. A fixture may never talk off loopback.
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self,*a,**k):
            return None
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    try:
        with opener.open(req,timeout=5) as res:
            raw=res.read()
            assert res.status == want,(path,res.status,want)
            return json.loads(raw) if raw[:1] in (b'{', b'[') else {}
    except urllib.error.HTTPError as error:
        assert error.code==want,(path,error.code,want)
        return {}

async def read_kind(ws, typ):
    async with asyncio.timeout(5):
        while True:
            msg=json.loads(await ws.recv())
            if msg['type']==typ:
                return msg.get('payload', {})

def fixture_lpush_permission(allow):
    # The controlled denial is only for the labelled disposable CI container.
    cid = os.environ.get('SMSGATE_TEST_REDIS_CONTAINER', '')
    password = os.environ.get('SMSGATE_TEST_REDIS_PASSWORD', '')
    assert len(cid) == 64 and all(c in '0123456789abcdef' for c in cid)
    assert len(password) == 48 and all(c in '0123456789abcdef' for c in password)
    label = subprocess.check_output(
        ['docker', 'inspect', '--format', '{{index .Config.Labels "smsgate.fixture"}}', cid],
        text=True, timeout=5).strip()
    assert label == '1'
    outcome = subprocess.check_output(
        ['docker', 'exec', '-e', 'REDISCLI_AUTH=' + password, cid, 'redis-cli', '--raw',
         'ACL', 'SETUSER', 'default', '+lpush' if allow else '-lpush'],
        text=True, timeout=5).strip()
    assert outcome == 'OK'


async def measure(base,wbase,secret,run_redis_overlap=False):
    app_call=lambda path,**kw:request(base,path,**kw)
    def login(user):
        return app_call('/api/v1/auth/login',body={
            'mode':'simple_signin','username':user,'password':secret})['session_token']
    operator=login('fixture-operator@example.invalid')
    restricted=login('fixture-restricted@example.invalid')
    app_call('/api/v1/events',want=401)
    app_call('/api/v1/events',token=restricted,want=403)
    try:
        async with websockets.connect(wbase,additional_headers={'Authorization': 'Bearer '+restricted},
                                      proxy=None,open_timeout=3):
            raise AssertionError('restricted viewer unexpectedly admitted')
    except websockets.InvalidStatus as exc:
        assert exc.response.status_code==403
    pair=app_call('/api/v1/pairing/session',token=operator,body={})['session_id']
    dev=app_call('/api/v1/pairing/complete',body={'session_id':pair,'device_name':'Synthetic test relay'})
    dev_id,dev_token=dev['device_id'],dev['device_token']
    client_args=dict(additional_headers={'Authorization': 'Bearer '+operator},proxy=None,open_timeout=3)
    times=[]
    stamp=dt.datetime.now(dt.timezone.utc).isoformat()
    def event(i):
        # Plain text, with letters only so the test doesn't exercise code harvesting.
        label=chr(ord('a')+i//26)+chr(ord('a')+i%26)
        return {'id':'fixture-'+label,'device_id':dev_id,
                'number_e164':'+15550109999','sender':'fixture-only',
                'content':'Synthetic delivery marker '+label,'device_received_at':stamp}
    def ingest(e):
        return app_call('/api/v1/ingest',token=dev_token,device=dev_id,body={'events':[e]})
    async with websockets.connect(wbase,**client_args) as ws:
        await read_kind(ws,'WELCOME')
        await read_kind(ws,'SNAPSHOT')
        for i in range(64):
            e=event(i)
            start=time.perf_counter_ns()
            res=await asyncio.to_thread(ingest,e)
            assert res['accepted']==1 and res['deduped']==0
            msg=await read_kind(ws,'EVENT_NEW')
            assert msg['event']['id']==e['id'] and msg['event']['content']==e['content']
            times.append((time.perf_counter_ns()-start)/1_000_000)
        e=event(63)
        res=await asyncio.to_thread(ingest,e)
        assert res['accepted']==0 and res['deduped']==1
        await asyncio.to_thread(app_call,f"/api/v1/events/{e['id']}/claim",token=operator,body={})
        update=await read_kind(ws,'EVENT_UPDATE')
        assert update['event']['id']==e['id'] and update['event']['state']=='claimed', update['event'].get('state')
    async with websockets.connect(wbase,**client_args) as ws:
        await read_kind(ws,'WELCOME')
        snap=await read_kind(ws,'SNAPSHOT')
        assert sum(x['id']==event(63)['id'] and x['state']=='claimed' for x in snap['events'])==1
        if run_redis_overlap:
            # One ordinary claim while twelve distinct synthetic messages arrive.
            extra = [event(i) for i in range(64, 76)]
            claimed = event(62)['id']
            async with asyncio.timeout(10):
                results = await asyncio.gather(
                    asyncio.to_thread(app_call, f'/api/v1/events/{claimed}/claim', token=operator, body={}),
                    *(asyncio.to_thread(ingest, item) for item in extra),
                )
            assert all(item['accepted']==1 and item['deduped']==0 for item in results[1:])
            visible = app_call('/api/v1/events?limit=20', token=operator)['events']
            for row in extra:
                assert sum(item['id']==row['id'] and item['content']==row['content'] for item in visible)==1
            assert sum(item['id']==claimed and item['state']=='claimed' for item in visible)==1
            print('Concurrent fixture: twelve synthetic appends and one claim all remain visible.')
        if run_redis_overlap and os.environ.get('SMSGATE_TEST_REDIS_CONTAINER'):
            failure = event(76)
            await asyncio.to_thread(fixture_lpush_permission, False)
            try:
                await asyncio.to_thread(app_call, '/api/v1/ingest', token=dev_token, device=dev_id,
                                        body={'events': [failure]}, want=503)
                latest = app_call('/api/v1/events?limit=20', token=operator)['events']
                assert not any(row['id'] == failure['id'] for row in latest)
                # The connection includes overlap notifications; only the failed event is forbidden.
                try:
                    async with asyncio.timeout(.25):
                        while True:
                            msg = json.loads(await ws.recv())
                            assert msg.get('payload', {}).get('event', {}).get('id') != failure['id']
                except TimeoutError:
                    pass
            finally:
                await asyncio.to_thread(fixture_lpush_permission, True)
            res = await asyncio.to_thread(ingest, failure)
            assert res['accepted'] == 1 and res['deduped'] == 0
            async with asyncio.timeout(5):
                while True:
                    msg = await read_kind(ws, 'EVENT_NEW')
                    if msg['event']['id'] == failure['id']:
                        assert msg['event']['content'] == failure['content']
                        break
            print('Controlled Redis write denial returned 503 without fanout; an identical retry was retained and broadcast.')
        await asyncio.to_thread(app_call,'/api/v1/auth/logout',body={'session_token':operator})
        try:
            async with asyncio.timeout(3):
                while True: await ws.recv()
        except websockets.ConnectionClosed:
            pass
    app_call('/api/v1/events',token=operator,want=401)
    times.sort()
    print('Synthetic loopback: 64 matching events; dedupe, claim, reconnect snapshot, role denial and revocation passed.')
    print('Client ingest start through matching WS receive (includes HTTP response): P50 {:.2f} ms, P95 {:.2f} ms, P99 {:.2f} ms'.format(
        statistics.median(times),times[math.ceil(0.95*len(times))-1],times[math.ceil(0.99*len(times))-1]))

@contextmanager
def running_fixture_server(server, d, cfg_path, base):
    with open(d/'server.log','ab') as log:
        proc=subprocess.Popen([server],cwd=d,
            env={'SYNC_CONFIG_PATH':str(cfg_path),'RUST_LOG':'warn','PATH':os.defpath},
            stdout=log,stderr=log)
        try:
            for _ in range(70):
                assert proc.poll() is None,'local fixture server exited before readiness'
                try:
                    request(base,'/healthz')
                    break
                except urllib.error.URLError:
                    time.sleep(.1)
            else:
                raise AssertionError('local fixture server did not become ready')
            yield
        finally:
            proc.terminate()
            try: proc.wait(timeout=3)
            except subprocess.TimeoutExpired: proc.kill();proc.wait()


async def verify_app_restart(base, wbase, secret):
    operator=request(base,'/api/v1/auth/login',body={
        'mode':'simple_signin','username':'fixture-operator@example.invalid',
        'password':secret})['session_token']
    options=dict(additional_headers={'Authorization': 'Bearer '+operator},proxy=None,open_timeout=3)
    async with websockets.connect(wbase,**options) as ws:
        await read_kind(ws,'WELCOME')
        snapshot=await read_kind(ws,'SNAPSHOT')
    visible=snapshot['events']
    assert sum(row['id']=='fixture-ck' and row['state']=='claimed' for row in visible)==1
    for i in range(64,76):
        label=chr(ord('a')+i//26)+chr(ord('a')+i%26)
        assert sum(row['id']=='fixture-'+label and
                   row['content']=='Synthetic delivery marker '+label for row in visible)==1
    print('After restarting only the fixture server, Redis-backed WebSocket snapshot retained the claim and all twelve overlapping deliveries.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--server-binary', required=True, type=Path,
                        help='local syncserver build to start on loopback')
    parser.add_argument('--redis-local-port', type=int,
                        help='port of a fresh disposable Redis fixture on 127.0.0.1')
    args = parser.parse_args()
    if args.redis_local_port is not None and not 1024 <= args.redis_local_port <= 65535:
        parser.error('--redis-local-port must be an unprivileged TCP port')
    server = args.server_binary.resolve(strict=True)
    if not server.is_file():
        parser.error('--server-binary must be a file')
    with tempfile.TemporaryDirectory(prefix='sms-safe-fixture-') as name:
        d=Path(name)
        with socket.socket() as reserve:
            reserve.bind(('127.0.0.1',0))
            port=reserve.getsockname()[1]
        cfg=json.loads(CONFIG_TEMPLATE.read_text(encoding='utf-8'))
        secret=secrets.token_urlsafe(27)+'Aa9!'
        cfg['server'].update(host='127.0.0.1',port=port,ws_snapshot_limit=20)
        if args.redis_local_port is not None:
            redis_pw = os.environ.get('SMSGATE_TEST_REDIS_PASSWORD', '')
            if len(redis_pw) != 48 or any(c not in '0123456789abcdef' for c in redis_pw):
                parser.error('the Redis fixture needs its generated 48-character hex password')
            cfg['hot_store'] = {'mode': 'redis', 'redis_url': f'redis://:{redis_pw}@127.0.0.1:{args.redis_local_port}/0'}
            print('Synthetic fixture: disposable Redis backend on IPv4 localhost only.', flush=True)
        cfg['database'].update(path=str(d/'fixture-store.json'),enable_audit_log=False)
        cfg['auth'].update(password_pepper=secrets.token_hex(24),domain_shared_secret=None,
                           bootstrap_admin_username='fixture-operator',require_admin_totp=False)
        cfg['pairing']['bootstrap_device']=None
        cfg['seeding']={'users':[
            {'username':'fixture-operator@example.invalid','password':secret,'role':'admin'},
            {'username':'fixture-restricted@example.invalid','password':secret,'role':'restricted'},
        ],'numbers':[],'devices':[]}
        cfg['rbac']['roles'].append({'name':'restricted','precedence':1,'permissions':[]})
        cfg_path=d/'fixture.json'
        with open(cfg_path,'x',opener=lambda p,f:os.open(p,f,0o600)) as f: json.dump(cfg,f)
        base=f'http://127.0.0.1:{port}'
        wbase=f'ws://127.0.0.1:{port}/api/v1/ws'
        with running_fixture_server(server, d, cfg_path, base):
            asyncio.run(measure(base,wbase,secret,run_redis_overlap=args.redis_local_port is not None))
        if args.redis_local_port is not None:
            with running_fixture_server(server, d, cfg_path, base):
                asyncio.run(verify_app_restart(base,wbase,secret))

if __name__=='__main__': main()
