"""仅供离线集成测试：127.0.0.1 SSH 公钥认证和最小空仓库 ref 广告。

默认不执行 Git。仅 --git-dir 模式转发到指定的临时裸库；不执行 shell。
只接受测试传入的公钥。主机私钥仅在内存中。
启动：python -u scripts/ssh-local-test-server.py --authorized-key TEMP.pub
stdin 接受 rotate/stop；stdout 是 ready/rotated JSON。--self-test 验证服务自身。
"""
import argparse
import base64
import io
import json
import logging
import os
import socket
import subprocess
import threading

import paramiko
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ed25519

logging.getLogger("paramiko").setLevel(logging.CRITICAL)


def new_key():
    pem = ed25519.Ed25519PrivateKey.generate().private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.OpenSSH,
        serialization.NoEncryption(),
    )
    return paramiko.Ed25519Key.from_private_key(io.StringIO(pem.decode("ascii")))


class Server:
    def __init__(self, authorized, events=None, git_dir=None):
        self.authorized = authorized
        self.events = events
        self.git_dir = git_dir
        self.lock = threading.Lock()
        self.key = new_key()
        self.stopped = threading.Event()
        self.transports = []
        self.workers = []
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(8)
        self.listener.settimeout(0.2)
        self.port = self.listener.getsockname()[1]
        self.thread = threading.Thread(target=self.accept, daemon=True)
        self.thread.start()

    def event(self, name):
        if self.events:
            with self.lock:
                with open(self.events, "a", encoding="utf-8") as output:
                    output.write(json.dumps({"event": name}) + "\n")

    def info(self, event):
        return {"event": event, "port": self.port, "algorithm": self.key.get_name(),
                "raw_key": self.key.get_base64()}

    def rotate(self):
        self.key = new_key()
        return self.info("rotated")

    def accept(self):
        while not self.stopped.is_set():
            try:
                client, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            client.settimeout(8)
            worker = threading.Thread(target=self.serve, args=(client, self.key), daemon=True)
            self.workers.append(worker)
            worker.start()

    def serve_git(self, channel, service):
        # 与 git_command 一致，禁用全局配置、钩子及凭据。仅记录临时库的协议包头。
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                   GIT_ATTR_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0", LC_ALL="C",
                   GIT_TRACE_PACKET=os.path.join(self.git_dir, service + ".trace"))
        args = ["git", "-c", "core.hooksPath=/dev/null", "-c", "credential.helper=", service, "."]
        channel.settimeout(15)
        with subprocess.Popen(args, cwd=self.git_dir, env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE) as process:
            # 两个方向独立转发，不能等客户端先发 EOF，Git 必须先发引用公告。
            def forward_input():
                try:
                    with process.stdin as stream:
                        while data := channel.recv(65536):
                            stream.write(data)
                            stream.flush()
                except (EOFError, OSError):
                    pass

            writer = threading.Thread(target=forward_input, daemon=True)
            writer.start()
            try:
                while data := process.stdout.read1(65536):
                    channel.sendall(data)
                channel.send_exit_status(process.wait(timeout=5))
            finally:
                if process.poll() is None:
                    process.kill()
                channel.close()
                writer.join(2)

    def serve(self, client, host_key):
        owner = self
        service = None

        class Auth(paramiko.ServerInterface):
            def get_allowed_auths(self, username):
                return "publickey"

            def check_auth_publickey(self, username, key):
                if username == "git" and key.asbytes() == owner.authorized:
                    return paramiko.AUTH_SUCCESSFUL
                return paramiko.AUTH_FAILED

            def check_channel_request(self, kind, chanid):
                return paramiko.OPEN_SUCCEEDED if kind == "session" else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

            def check_channel_exec_request(self, channel, command):
                nonlocal service
                # 不解析或执行客户端命令，路径和子命令均为固定白名单。
                if service is not None:
                    return False
                if command == b"git-upload-pack '/offline.git'":
                    service = "upload-pack"
                elif owner.git_dir and command == b"git-receive-pack '/offline.git'":
                    service = "receive-pack"
                else:
                    return False
                # 收到认证后的 exec 才记成功，不能把无签名 publickey probe 当认证通过。
                owner.event("authenticated_exec")
                ready.set()
                return True

        transport = paramiko.Transport(client)
        transport.banner_timeout = 8
        transport.auth_timeout = 8
        self.transports.append(transport)
        ready = threading.Event()
        try:
            transport.add_server_key(host_key)
            transport.start_server(server=Auth())
            channel = transport.accept(8)
            if channel is None or not ready.wait(8):
                return
            if self.git_dir:
                self.serve_git(channel, service)
                return
            # Git v0 空仓库的伪引用，仅用于 connect_auth 的 ref 握手。
            body = b"0" * 40 + b" capabilities^{}\x00multi_ack thin-pack side-band-64k ofs-delta\n"
            channel.sendall(f"{len(body) + 4:04x}".encode("ascii") + body + b"0000")
            while transport.is_active() and not self.stopped.wait(0.05):
                if channel.closed:
                    break
        except (EOFError, OSError, paramiko.SSHException):
            # 拒绝主机身份和错误口令的连接主动断开属于测试正常路径。
            pass
        finally:
            transport.close()

    def close(self):
        self.stopped.set()
        self.listener.close()
        self.thread.join(2)
        for transport in self.transports:
            transport.close()
        for worker in self.workers:
            worker.join(2)


def self_test():
    key = new_key()
    server = Server(key.asbytes())
    try:
        first = server.key.asbytes()
        for _ in range(2):
            with socket.create_connection(("127.0.0.1", server.port), timeout=5) as sock:
                with paramiko.Transport(sock) as transport:
                    transport.connect(username="git", pkey=key, hostkey=server.key)
                    assert transport.is_authenticated()
                    channel = transport.open_session(timeout=5)
                    channel.settimeout(5)
                    channel.exec_command("git-upload-pack '/offline.git'")
                    received = b""
                    while not received.endswith(b"0000"):
                        block = channel.recv(1024)
                        assert block, "ref 广告提前结束"
                        received += block
                    assert b"capabilities^{}\x00" in received
            server.rotate()
        assert first != server.key.asbytes()
        print("PASS: loopback Ed25519 signed auth, ref advertisement, host-key rotation", flush=True)
    finally:
        server.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--authorized-key")
    parser.add_argument("--events")
    parser.add_argument("--git-dir", type=os.path.abspath, help="仅限本次测试创建的临时裸库")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    if not args.authorized_key:
        parser.error("--authorized-key is required")
    with open(args.authorized_key, encoding="utf-8") as source:
        fields = source.read().split()
    if len(fields) < 2 or fields[0] != "ssh-ed25519":
        parser.error("only a test Ed25519 public key is accepted")
    server = Server(base64.b64decode(fields[1], validate=True), args.events, args.git_dir)
    try:
        print(json.dumps(server.info("ready")), flush=True)
        import sys
        for line in sys.stdin:
            if line.strip() == "rotate":
                print(json.dumps(server.rotate()), flush=True)
            elif line.strip() == "stop":
                break
    finally:
        server.close()


if __name__ == "__main__":
    main()
