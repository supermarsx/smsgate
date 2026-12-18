"""Loopback-only syncserver smoke with synthetic messages and disposable sessions."""
import argparse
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

async def measure(base,wbase,secret):
    app_call=lambda path,**kw:request(base,path,**kw)
    def login(user):
        return app_call('/api/v1/auth/login',body={
            'mode':'simple_signin','username':user,'password':secret})['session_token']
    operator=login('fixture-operator@example.invalid')
    restricted=login('fixture-restricted@example.invalid')
    app_call('/api/v1/events',want=401)
    app_call('/api/v1/events',token=restricted,want=403)
    app_call('/api/v1/ws/ticket',token=restricted,body={},want=403)
    app_call('/api/v1/ws/ticket',body={},want=401)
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
    browser_ticket = app_call('/api/v1/ws/ticket',token=operator,body={})['ticket']
    ticket_url = f'{wbase}?ticket={browser_ticket}'
    async with websockets.connect(ticket_url,proxy=None,open_timeout=3) as ws:
        await read_kind(ws,'WELCOME')
        try:
            async with websockets.connect(ticket_url,proxy=None,open_timeout=3):
                raise AssertionError('single-use upgrade ticket was accepted twice')
        except websockets.InvalidStatus as exc:
            assert exc.response.status_code==401
        snap=await read_kind(ws,'SNAPSHOT')
        assert sum(x['id']==event(63)['id'] and x['state']=='claimed' for x in snap['events'])==1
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

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--server-binary', required=True, type=Path,
                        help='local syncserver build to start on loopback')
    args = parser.parse_args()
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
        cfg['database'].update(path=str(d/'fixture-store.json'),enable_audit_log=False)
        cfg['auth'].update(password_pepper=secrets.token_hex(24),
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
        with open(d/'server.log','wb') as log:
            proc=subprocess.Popen([server],cwd=d,
                env={'SYNC_CONFIG_PATH':str(cfg_path),'RUST_LOG':'warn','PATH':os.defpath},
                stdout=log,stderr=log)
            try:
                for _ in range(70):
                    assert proc.poll() is None,'local server exited before readiness'
                    try:
                        request(base,'/healthz')
                        break
                    except urllib.error.URLError:
                        time.sleep(.1)
                else:
                    raise AssertionError('local server did not become ready')
                asyncio.run(measure(base,f'ws://127.0.0.1:{port}/api/v1/ws',secret))
            finally:
                proc.terminate()
                try: proc.wait(timeout=3)
                except subprocess.TimeoutExpired: proc.kill();proc.wait()

if __name__=='__main__': main()
