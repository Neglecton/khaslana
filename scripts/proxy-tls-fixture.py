"""仅供隔离测试。python -I -B -u proxy-tls-fixture.py <尚不存在的临时子目录>

输出 ready 后，proxy-ca.pem 供隔离客户端的 SSL_CERT_FILE 使用。每行命令
返回一次性 HTTPS 代理端口，连接结束后输出 ok。Git / 设备 SSH 可发送
wrap <已有 HTTP 代理端口>，继续由原夹具校验 CONNECT、认证和目标。
多连接模式 wrap <代理端口> <源站端口或 0> 返回两个前端端口，发送 stop 后收尾。
"""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
from http.client import parse_headers
from ipaddress import ip_address
from pathlib import Path
import select
import socket
import ssl
import sys
import tempfile
from threading import Event

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

HOST = "127.0.0.1"
ORIGIN = "origin.invalid"
TIMEOUT = 10
OK = b"HTTP/1.1 200 Connection Established\r\n\r\n"
PEM = serialization.Encoding.PEM


def issue(name, issuer=None, san=None):
    key = ec.generate_private_key(ec.SECP256R1())
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, name)])
    now = datetime.now(timezone.utc)
    builder = (x509.CertificateBuilder()
               .subject_name(subject)
               .issuer_name(issuer[0].subject if issuer else subject)
               .public_key(key.public_key())
               .serial_number(x509.random_serial_number())
               .not_valid_before(now - timedelta(minutes=5))
               .not_valid_after(now + timedelta(days=1))
               .add_extension(x509.BasicConstraints(ca=issuer is None, path_length=None), True))
    if san is not None:
        builder = builder.add_extension(x509.SubjectAlternativeName([san]), False)
        builder = builder.add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), False)
    return builder.sign(issuer[1] if issuer else key, hashes.SHA256()), key


def contexts(directory):
    directory.mkdir()
    proxy = issue("Klado proxy test CA")
    origin = issue("Klado origin test CA")
    for name, (cert, _) in [("proxy", proxy), ("origin", origin)]:
        (directory / f"{name}-ca.pem").write_bytes(cert.public_bytes(PEM))

    def server(ca, san):
        cert, key = issue("Klado loopback", ca, san)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        # 根私钥只在内存中。SSLContext 载入叶证书后立刻删除临时密钥文件。
        tmp = tempfile.NamedTemporaryFile(dir=directory, delete=False)
        try:
            with tmp:
                tmp.write(key.private_bytes(PEM, serialization.PrivateFormat.PKCS8,
                                            serialization.NoEncryption()))
                tmp.write(cert.public_bytes(PEM))
            ctx.load_cert_chain(tmp.name)
        finally:
            Path(tmp.name).unlink()
        return ctx

    # 错误名称和错误签发者每次只换一项。另一层的信任根不能越界生效。
    proxy_ip = x509.IPAddress(ip_address(HOST))
    origin_dns = x509.DNSName(ORIGIN)
    git_origin = server(origin, x509.DNSName("localhost"))
    git_origin.sni_callback = lambda sock, name, ctx: (
        None if name == "localhost" else ssl.ALERT_DESCRIPTION_UNRECOGNIZED_NAME
    )
    return {
        "git-origin": git_origin,
        "proxy": server(proxy, proxy_ip),
        "proxy-name": server(proxy, origin_dns),
        "proxy-issuer": server(origin, proxy_ip),
        "origin": server(origin, origin_dns),
        "origin-name": server(origin, proxy_ip),
        "origin-issuer": server(proxy, origin_dns),
    }


def listen():
    listener = socket.create_server((HOST, 0))
    listener.settimeout(TIMEOUT)
    return listener


def relay(client, port, *, https_origin=False):
    # 端口只取自测试控制管道或本进程刚创建的监听器，不解析 CONNECT 提供的地址。
    with socket.create_connection((HOST, port), TIMEOUT) as backend:
        while True:
            ready = [client] if client.pending() else select.select([client, backend], [], [], TIMEOUT)[0]
            assert ready, "转发超时"
            for src in ready:
                data = src.recv(65536)
                if not data:
                    if https_origin and src is backend:
                        # git http-backend 可用连接关闭界定响应体。向 rustls 发送 close_notify，
                        # 避免将正常的响应结束混同于传输被截断。
                        client.settimeout(1)
                        try:
                            client.unwrap().close()
                        except (ssl.SSLEOFError, TimeoutError):
                            pass
                    return
                (backend if src is client else client).sendall(data)


def forward(listener, ctx, backend, stop, https_origin):
    # 每个前端独占一个线程。Git 的公告、POST、401 重试可能各自建立 TLS 连接。
    listener.settimeout(0.05)
    count = 0
    while not stop.is_set():
        try:
            raw, _ = listener.accept()
        except socket.timeout:
            continue
        with raw:
            raw.settimeout(TIMEOUT)
            with ctx.wrap_socket(raw, server_side=True) as client:
                count += 1
                try:
                    relay(client, backend, https_origin=https_origin)
                except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError):
                    # SSH 拒绝指纹或口令时任意一端均可能先关闭，认证结果由原服务核对。
                    pass
    assert count > 0, "没有收到 TLS 连接"


def wrap_many(proxy_port, origin_port, certs):
    stop = Event()
    with ExitStack() as sockets, ThreadPoolExecutor(max_workers=2) as pool:
        jobs = []
        try:
            front = 0
            if proxy_port:
                proxy = sockets.enter_context(listen())
                jobs.append(pool.submit(forward, proxy, certs["proxy"], proxy_port, stop, False))
                front = proxy.getsockname()[1]
            port = 0
            if origin_port:
                origin = sockets.enter_context(listen())
                jobs.append(pool.submit(forward, origin, certs["git-origin"], origin_port, stop, True))
                port = origin.getsockname()[1]
            print(front, port)
            assert sys.stdin.readline().strip() == "stop"
        finally:
            stop.set()
        for job in jobs:
            job.result()


def headers(stream, request):
    with stream.makefile("rb") as reader:
        assert reader.readline(8192) == request + b"\r\n"
        return parse_headers(reader)


def https_origin(listener, ctx, mode):
    names = []
    ctx.sni_callback = lambda sock, name, context: names.append(name)
    with listener.accept()[0] as raw:
        raw.settimeout(TIMEOUT)
        try:
            tls = ctx.wrap_socket(raw, server_side=True)
        except (ssl.SSLError, ConnectionResetError):
            # 转发层可能在告警送达前已收到 EOF。Rust 端另核对具体的证书错误。
            assert mode != "origin" and names == [ORIGIN]
            return
        with tls:
            assert mode == "origin" and names == [ORIGIN]
            request = headers(tls, b"GET /probe HTTP/1.1")
            assert request["Host"] == ORIGIN and "Proxy-Authorization" not in request
            assert request["Authorization"] == "Bearer local-fixture"
            tls.sendall(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 6\r\n\r\nsecure")


def connect(client, mode, certs):
    request = headers(client, b"CONNECT origin.invalid:443 HTTP/1.1")
    assert request["Host"] == "origin.invalid:443" and "Authorization" not in request
    auth = base64.b64encode(b"user@fixture:proxy/only").decode("ascii")
    assert request.get_all("Proxy-Authorization") == ["Basic " + auth]
    if mode in ("403", "407"):
        challenge = 'Proxy-Authenticate: Basic realm="fixture"\r\n' if mode == "407" else ""
        client.sendall(f"HTTP/1.1 {mode} Denied\r\n{challenge}Content-Length: 0\r\n\r\n".encode("ascii"))
    elif mode in ("ssh", "cancel"):
        if mode == "ssh":
            # 与 CONNECT 响应合并发送，验证 SSH 首包不会被代理层预读丢弃。
            client.sendall(OK + b"SSH-2.0-loopback\r\n")
            with client.makefile("rb") as reader:
                assert reader.read(4) == b"ping"
            client.sendall(b"pong")
        else:
            print("waiting")
        # 先于客户端的 10 秒握手期限检查回收，避免把等待超时误当作主动取消。
        client.settimeout(3)
        try:
            assert client.recv(1) == b""
        except ConnectionResetError:
            # Windows 在对端尚有未读 TLS 记录时也可能以 RST 结束连接。
            pass
    else:
        assert mode in ("origin", "origin-name", "origin-issuer")
        with listen() as listener, ThreadPoolExecutor(max_workers=1) as pool:
            result = pool.submit(https_origin, listener, certs[mode], mode)
            client.sendall(OK)
            relay(client, listener.getsockname()[1])
            result.result()


def serve(command, certs):
    mode, _, port = command.partition(" ")
    if mode == "wrap" and " " in port:
        proxy, origin = map(int, port.split())
        return wrap_many(proxy, origin, certs)
    with listen() as listener:
        print(listener.getsockname()[1])
        raw, _ = listener.accept()
    with raw:
        raw.settimeout(TIMEOUT)
        invalid = mode in ("proxy-name", "proxy-issuer")
        ctx = certs[mode] if invalid else certs["proxy"]
        try:
            tls = ctx.wrap_socket(raw, server_side=True)
        except ssl.SSLError as error:
            # 此时还没有 CONNECT。必须确实是客户端拒绝了证书，不能把协议失败算作通过。
            expected = {"proxy-name": "SSLV3_ALERT_BAD_CERTIFICATE", "proxy-issuer": "TLSV1_ALERT_UNKNOWN_CA"}
            if invalid and error.reason == expected[mode]:
                return
            raise
        with tls:
            assert not invalid, "代理证书没有被拒绝"
            if mode == "wrap":
                relay(tls, int(port))
            else:
                connect(tls, mode, certs)


if __name__ == "__main__":
    certificates = contexts(Path(sys.argv[1]))
    print("ready")
    for line in sys.stdin:
        serve(line.strip(), certificates)
        print("ok")
