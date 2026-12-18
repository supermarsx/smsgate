"""Loopback-only LDAPS test double for the bind and search used by syncserver."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import build_opener, ProxyHandler, Request

HTTP = build_opener(ProxyHandler({}))
USER_DN = b"CN=Pilot,DC=test"
GROUP_DN = b"CN=Operators,DC=test"
LOOKUP_DN = b"CN=Lookup,DC=test"
USER_PASSWORD = b"fixture-user-only"
LOOKUP_PASSWORD = b"fixture-bind-only"


def receive(stream):
    tag = stream.read(1)
    if not tag:
        return None, None
    size = stream.read(1)[0]
    if size & 128:
        size = int.from_bytes(stream.read(size & 127), "big")
    return tag[0], stream.read(size)


def pack(tag, *parts):
    data = b"".join(parts)
    length = len(data)
    if length < 128:
        size = bytes([length])
    else:
        raw = length.to_bytes((length.bit_length() + 7) // 8, "big")
        size = bytes([128 | len(raw)]) + raw
    return bytes([tag]) + size + data


def result(tag, code=0):
    return pack(tag, pack(10, bytes([code])), pack(4), pack(4))


def serve(sock, context, include_entry):
    try:
        with context.wrap_socket(sock, server_side=True) as tls:
            tls.settimeout(8)
            with tls.makefile("rb") as stream:
                while True:
                    tag, body = receive(stream)
                    if tag is None:
                        return
                    assert tag == 0x30
                    message = io.BytesIO(body)
                    tag, message_id = receive(message)
                    assert tag == 2
                    op, arg = receive(message)
                    if op == 0x60:
                        arg = io.BytesIO(arg)
                        assert receive(arg) == (2, b"\x03")
                        dn, password = receive(arg), receive(arg)
                        valid = (dn, password) in (
                            ((4, LOOKUP_DN), (128, LOOKUP_PASSWORD)),
                            ((4, USER_DN), (128, USER_PASSWORD)),
                        )
                        replies = [result(0x61, 0 if valid else 49)]
                    elif op == 0x63:
                        attr = pack(0x30, pack(4, b"memberOf"), pack(0x31, pack(4, GROUP_DN)))
                        replies = [pack(0x64, pack(4, USER_DN), pack(0x30, attr))] if include_entry else []
                        replies.append(result(0x65))
                    elif op == 0x42:
                        return
                    else:
                        raise AssertionError(f"Unexpected LDAP fixture operation {op}")
                    for reply in replies:
                        tls.sendall(pack(0x30, pack(2, message_id), reply))
    except ssl.SSLError:
        return  # The intentionally untrusted server certificate is refused.


def accept(sock, context, pool):
    tasks = []
    for include_entry in (True, True, False, True):
        conn, _ = sock.accept()
        tasks.append(pool.submit(serve, conn, context, include_entry))
    for task in tasks:
        task.result()


@contextmanager
def app(binary, env, cwd, ca=None):
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    values = {**os.environ, **env, "SYNC_PORT": str(port)}
    if ca is None:
        values.pop("SSL_CERT_FILE", None)
    else:
        values["SSL_CERT_FILE"] = str(ca)
    uri = f"http://127.0.0.1:{port}"
    with subprocess.Popen([binary], cwd=cwd, env=values,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            for _ in range(75):
                try:
                    HTTP.open(uri + "/healthz", timeout=.2).close()
                    break
                except OSError:
                    if process.poll() is not None:
                        raise RuntimeError(f"syncserver exited {process.returncode}")
                    time.sleep(.12)
            else:
                raise RuntimeError("syncserver not ready")
            yield uri
        finally:
            process.terminate()


def request(uri, path, *, payload=None, token=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = Request(uri + path, data=json.dumps(payload).encode() if payload else None, headers=headers)
    try:
        with HTTP.open(req, timeout=12) as res:
            return res.status, json.load(res)
    except HTTPError as err:
        return err.code, {}


def login(uri, password):
    return request(uri, "/api/v1/auth/domain_signin",
                   payload={"mode": "domain_signin", "username": "pilot", "password": password})


def main(binary):
    binary = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory() as work, socket.socket() as mock:
        cwd = Path(work)
        ca, ca_key, csr, key, cert = (cwd / file for file in ("ca.pem", "ca.key", "server.csr", "server.key", "server.pem"))
        ext = cwd / "extensions"
        ext.write_text("subjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n")
        commands = [
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
             "-subj", "/CN=LDAPS fixture CA", "-addext", "basicConstraints=critical,CA:TRUE",
             "-keyout", str(ca_key), "-out", str(ca)],
            ["openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj",
             "/CN=localhost", "-keyout", str(key), "-out", str(csr)],
            ["openssl", "x509", "-req", "-in", str(csr), "-CA", str(ca), "-CAkey", str(ca_key),
             "-CAcreateserial", "-days", "1", "-sha256", "-extfile", str(ext), "-out", str(cert)],
        ]
        for argv in commands:
            subprocess.run(argv, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        mock.bind(("127.0.0.1", 0))
        mock.listen()
        mock.settimeout(30)
        port = mock.getsockname()[1]
        env = dict(SYNC_HOST="127.0.0.1", SYNC_AUTH_MODES="simple_signin,domain_signin",
                   SYNC_CONFIG_PATH=str(cwd / "no-config.json"), SYNC_LDAP_URL=f"ldaps://localhost:{port}",
                   SYNC_LDAP_BIND_DN=LOOKUP_DN.decode(), SYNC_LDAP_BIND_PASSWORD=LOOKUP_PASSWORD.decode(),
                   SYNC_LDAP_BASE_DN="DC=test", SYNC_LDAP_ALLOWED_GROUP_DN=GROUP_DN.decode())
        with ThreadPoolExecutor(max_workers=5) as pool:
            listener = pool.submit(accept, mock, context, pool)
            with app(binary, env, cwd, ca) as uri:
                code, payload = login(uri, USER_PASSWORD.decode())
                assert code == 200 and payload["role"] == "manager" and payload["user_id"] == "ldap:" + USER_DN.decode()
                token = payload["session_token"]
                assert request(uri, "/api/v1/events", token=token)[0] == 200
                assert request(uri, "/api/v1/contacts", token=token)[0] == 403
                assert login(uri, "fixture-invalid")[0] == 422
                assert login(uri, USER_PASSWORD.decode())[0] == 422
            with app(binary, env, cwd) as uri:
                assert login(uri, USER_PASSWORD.decode())[0] == 422
            listener.result()
    print("LDAPS loopback passed: scoped session, event access, contact refusal, wrong password, missing user, untrusted TLS.")


if __name__ == "__main__":
    main(sys.argv[1])
