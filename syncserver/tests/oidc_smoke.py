"""Loopback-only fake OIDC provider for the SMSGate auth flow."""
import base64, hashlib, json, os, socket, ssl, subprocess, tempfile, threading, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit
from urllib.request import build_opener, ProxyHandler, Request
from urllib.error import HTTPError

http=build_opener(ProxyHandler({}))
def encode(value):
    return base64.urlsafe_b64encode(value).rstrip(b'=').decode()
def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        return sock.getsockname()[1]
def arguments(argv, **kwargs):
    return subprocess.run(argv, check=True, stderr=subprocess.DEVNULL, stdout=subprocess.PIPE, **kwargs).stdout
def post(base, path, body=None):
    req=Request(base+path,data=json.dumps(body or {}).encode(),headers={"Content-Type":"application/json"})
    try:
        with http.open(req,timeout=20) as res:
            return res.status,res.headers,json.load(res)
    except HTTPError as e:
        return e.code,e.headers,json.load(e)

def run(binary):
    binary = str(Path(binary).resolve(strict=True))
    with tempfile.TemporaryDirectory() as work:
        work=Path(work)
        ca, ca_key, csr, key, cert, sigkey = (work/p for p in ("ca.pem","ca.key","server.csr","server.key","server.pem","signing.key"))
        ext=work/"extensions"
        ext.write_text("subjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n")
        arguments(["openssl","req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=Fixture CA","-addext","basicConstraints=critical,CA:TRUE","-keyout",str(ca_key),"-out",str(ca)])
        arguments(["openssl","req","-new","-newkey","rsa:2048","-nodes","-subj","/CN=localhost","-keyout",str(key),"-out",str(csr)])
        arguments(["openssl","x509","-req","-in",str(csr),"-CA",str(ca),"-CAkey",str(ca_key),"-CAcreateserial","-days","1","-sha256","-extfile",str(ext),"-out",str(cert)])
        arguments(["openssl","genrsa","-out",str(sigkey),"2048"])
        modulus=bytes.fromhex(arguments(["openssl","rsa","-in",str(sigkey),"-noout","-modulus"]).decode().strip().split("=",1)[1])
        redirect="https://dashboard.example.test/login"
        idp_port, app_port = port(),port()
        issuer=f"https://localhost:{idp_port}/provider"
        api=f"http://127.0.0.1:{app_port}"
        transactions={}
        app_id="fixture-app"
        secret="fixture-client-secret"
        access_token="fixture-access-token"
        def sign(claims):
            header=encode(json.dumps({"alg":"RS256","typ":"JWT","kid":"fixture-key"}).encode())
            payload=encode(json.dumps(claims).encode())
            text=f"{header}.{payload}".encode()
            signature=arguments(["openssl","dgst","-sha256","-sign",str(sigkey)],input=text)
            return text.decode()+"."+encode(signature)
        class Provider(BaseHTTPRequestHandler):
            def log_message(self,*_): pass
            def emit(self,status,body):
                data=json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type","application/json")
                self.send_header("Content-Length",str(len(data)))
                self.end_headers();self.wfile.write(data)
            def do_GET(self):
                if self.path=="/provider/.well-known/openid-configuration":
                    self.emit(200, {
                        "issuer":issuer, "authorization_endpoint":issuer+"/authorize",
                        "token_endpoint":issuer+"/token", "jwks_uri":issuer+"/jwks",
                        "response_types_supported":["code"], "subject_types_supported":["public"],
                        "id_token_signing_alg_values_supported":["RS256"],
                        "code_challenge_methods_supported":["S256"],
                        "token_endpoint_auth_methods_supported":["client_secret_basic"],
                    })
                elif self.path=="/provider/jwks":
                    self.emit(200, {"keys":[{"kty":"RSA","kid":"fixture-key","alg":"RS256","use":"sig","n":encode(modulus),"e":"AQAB"}]})
                else:
                    self.emit(404,{})
            def do_POST(self):
                fields=parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
                code=fields.get("code",[""])[0]
                prepared=transactions.pop(code,None)
                proof=fields.get("code_verifier",[""])[0]
                auth="Basic "+base64.b64encode(f"{app_id}:{secret}".encode()).decode()
                if self.path!="/provider/token" or not prepared or self.headers.get("Authorization")!=auth \
                   or fields.get("grant_type")!=["authorization_code"] or fields.get("redirect_uri")!=[redirect] \
                   or encode(hashlib.sha256(proof.encode()).digest())!=prepared["challenge"]:
                    self.emit(400,{"error":"invalid_grant"})
                    return
                now=int(time.time())
                claims=dict(iss=issuer,aud=app_id,sub="approved",iat=now,exp=now+120,nonce=prepared["nonce"],
                            at_hash=encode(hashlib.sha256(access_token.encode()).digest()[:16]))
                claims.update(prepared.get("override",{}))
                self.emit(200,{"token_type":"Bearer","access_token":access_token,"id_token":sign(claims)})
        peer=ThreadingHTTPServer(("localhost",idp_port),Provider)
        ctx=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER);ctx.load_cert_chain(cert,key)
        peer.socket=ctx.wrap_socket(peer.socket,server_side=True)
        thread=threading.Thread(target=peer.serve_forever,daemon=True);thread.start()
        env={**os.environ,"SYNC_HOST":"127.0.0.1","SYNC_PORT":str(app_port),"SYNC_AUTH_MODES":"simple_signin,oauth",
             "SYNC_CONFIG_PATH":str(work/"no-config.json"),"SYNC_OIDC_ISSUER":issuer,
             "SYNC_OIDC_CLIENT_ID":app_id,"SYNC_OIDC_CLIENT_SECRET":secret,"SYNC_OIDC_REDIRECT_URI":redirect,
             "SYNC_OIDC_ALLOWED_SUBJECTS":"approved","SYNC_OIDC_CA_PEM_FILE":str(ca)}
        with subprocess.Popen([binary],cwd=work,env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL) as process:
            try:
                for _ in range(80):
                    try:
                        with http.open(api+"/healthz",timeout=.25): pass
                        break
                    except OSError:
                        if process.poll() is not None: raise RuntimeError(f"syncserver exited {process.returncode}")
                        time.sleep(.12)
                else: raise RuntimeError("syncserver not ready")
                def start(code, override=None):
                    status, headers, body=post(api,"/api/v1/auth/oauth/start")
                    assert status==200 and headers["Cache-Control"]=="no-store",status
                    query=parse_qs(urlsplit(body["authorizationUrl"]).query)
                    assert query["code_challenge_method"]==["S256"] and query["redirect_uri"]==[redirect]
                    assert query["response_type"]==["code"] and query["state"]==[body["state"]]
                    assert "offline_access" not in query["scope"][0]
                    assert body["browserProof"] not in body["authorizationUrl"]
                    transactions[code]={"challenge":query["code_challenge"][0],"nonce":query["nonce"][0],"override":override or {}}
                    return dict(code=code,state=body["state"],browserProof=body["browserProof"])
                path="/api/v1/auth/oauth/callback"
                callback=start("fixture-valid")
                status, headers, response=post(api,path,callback)
                assert status==200 and response["role"]=="manager" and response["user_id"].startswith("oidc:"),status
                assert headers["Cache-Control"]=="no-store"
                assert access_token not in json.dumps(response)
                auth_header = {"Authorization": f"Bearer {response['session_token']}"}
                with http.open(Request(api+"/api/v1/events", headers=auth_header), timeout=5) as feed:
                    assert feed.status==200
                try:
                    http.open(Request(api+"/api/v1/contacts", headers=auth_header), timeout=5)
                    raise AssertionError("SSO operator gained contact access")
                except HTTPError as err:
                    assert err.code==403
                assert post(api,"/api/v1/auth/refresh",{"session_token":response["session_token"]})[0]==422
                assert post(api,path,callback)[0]==422
                callback=start("fixture-bad-state")
                assert post(api,path,{**callback,"state":"different"})[0]==422
                assert post(api,path,callback)[0]==422
                assert "fixture-bad-state" in transactions
                for field,value in (("sub","unapproved"),("iss","https://wrong.example.test"),("aud","unexpected"),
                                    ("nonce","different"),("azp","different"),("at_hash","different"),("exp",1)):
                    status,_,body=post(api,path,start("fixture-"+field,{field:value}))
                    assert status==422,(field,status)
                assert post(api,"/api/v1/auth/login",{"mode":"oauth","username":"fixture","id_token":"untrusted"})[0]==422
            finally:
                process.terminate();peer.shutdown();peer.server_close()
        print("OIDC synthetic smoke passed: exact HTTPS issuer, real RS256 signature/JWKS, PKCE binding, subject/claims policy, no refresh/replay, old endpoint closed.")

if __name__=="__main__":
    import sys
    run(sys.argv[1])
