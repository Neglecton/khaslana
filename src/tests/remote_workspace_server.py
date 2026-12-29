"""仅由 remote_workspace_integration.rs 通过私有管道启动的回环 SSH 测试端。"""
import base64
import io
import json
import logging
import os
from pathlib import Path
import queue
import select
import shutil
import socket
import stat
import subprocess
import sys
import threading

import paramiko
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ed25519

logging.getLogger("paramiko").setLevel(logging.CRITICAL)


def host_key():
    pem = ed25519.Ed25519PrivateKey.generate().private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.OpenSSH,
        serialization.NoEncryption(),
    )
    return paramiko.Ed25519Key.from_private_key(io.StringIO(pem.decode("ascii")))


def native_shell(command, data):
    # 只使用父进程经管道下发的副本。SSH 通道传来的字节只用于比对。
    env = os.environ.copy()
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_ALLOW_PROTOCOL="file", GIT_TERMINAL_PROMPT="0", GIT_ATTR_NOSYSTEM="1",
               GIT_CEILING_DIRECTORIES=str(Path.cwd().parent), LC_ALL="C",
               GIT_CONFIG_COUNT="2", GIT_CONFIG_KEY_0="credential.helper", GIT_CONFIG_VALUE_0="",
               GIT_CONFIG_KEY_1="core.hooksPath", GIT_CONFIG_VALUE_1=os.devnull)
    if os.name == "nt" and "KLADO_TEST_POSIX_SHELL" in env:
        # Git Bash 仅在显式指定时使用，避免 PATH 恰好含 sh 时跳过原生 Windows 用例。
        path = Path(env["KLADO_TEST_POSIX_SHELL"])
        if not path.is_absolute() or path.name.lower() != "sh.exe" or not path.is_file():
            raise ValueError("KLADO_TEST_POSIX_SHELL 应为 Git Bash 的 sh.exe 绝对路径")
        shell = str(path)
        env["PATH"] = str(path.parent) + os.pathsep + env["PATH"]
        args = [shell, "-c", command]
    elif os.name == "nt":
        # Windows OpenSSH 默认把原始命令交给 cmd。禁用 AutoRun，去掉 Git Bash 的 sh，
        # 验证 POSIX 探测失败后真正通过系统 PowerShell 传递 Git 二进制流。
        system = Path(os.environ["SystemRoot"]) / "System32"
        shell = str(system / "cmd.exe")
        git = Path(shutil.which("git.exe")).parent
        env["PATH"] = os.pathsep.join(map(str, (system, system / "WindowsPowerShell/v1.0", git)))
        args = f'"{shell}" /d /s /c "{command}"'
    else:
        shell = "/bin/sh"
        args = [shell, "-c", command]
    return subprocess.run(args, executable=shell, input=data, capture_output=True,
                          timeout=20, env=env)


class TestDirectories(paramiko.SFTPServerInterface):
    """只读虚拟目录。SFTP 客户端不能通过测试服务访问宿主文件系统。"""
    def __init__(self, session):
        super().__init__(session)
        self.home = session.server.home
        self.realpath_calls = 0

    def canonicalize(self, path):
        # 允许长路径扩容重试，重复解析同一路径时让回归测试尽早失败。
        self.realpath_calls += 1
        if self.realpath_calls > 4:
            raise OSError('重复解析测试目录')
        return self.home if path == '.' else path

    def list_folder(self, path):
        if path not in ('.', self.home):
            return paramiko.SFTP_PERMISSION_DENIED
        entries = []
        for name, mode in [('项目', stat.S_IFDIR), ('ignored', stat.S_IFREG), ("work 'dir", stat.S_IFDIR)]:
            item = paramiko.SFTPAttributes()
            item.filename = name
            item.st_mode = mode | 0o500
            entries.append(item)
        return entries


class Session(paramiko.ServerInterface):
    def __init__(self, server):
        self.server = server
        self.requests = {}

    def get_allowed_auths(self, username):
        return "password,publickey"

    def check_auth_password(self, username, password):
        return self.auth(username, "password", password == self.server.password)

    def check_auth_publickey(self, username, key):
        return self.auth(username, "publickey", key.asbytes() == self.server.authorized)

    def auth(self, username, method, valid):
        with self.server.lock:
            self.server.attempts += 1
        if valid and username == self.server.username:
            self.method = method
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def check_channel_request(self, kind, chanid):
        if kind != "session":
            return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED
        self.requests[chanid] = queue.Queue(1)
        return paramiko.OPEN_SUCCEEDED

    def check_channel_subsystem_request(self, channel, name):
        # 先验证原生 shell 后备，再由测试管道显式启用虚拟 SFTP 子系统。
        self.requests[channel.get_id()].put_nowait(None)
        return bool(self.server.home and name == 'sftp' and
                    super().check_channel_subsystem_request(channel, name))

    def check_channel_exec_request(self, channel, command):
        permit = self.server.take_permit(command, self.method)
        self.requests[channel.get_id()].put_nowait(permit)
        return permit is not None


def execute(channel, permit):
    command, data = permit
    channel.settimeout(15)
    received = bytearray()
    while chunk := channel.recv(65536):
        received.extend(chunk)
        if len(received) > len(data):
            break
    # Windows Git 的参数也在 stdin 里，不能只匹配 EncodedCommand。
    if received != data:
        channel.send_exit_status(126)
        return
    result = native_shell(command, data)
    channel.sendall(result.stdout)
    channel.sendall_stderr(result.stderr)
    channel.send_exit_status(result.returncode)


def listener():
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    sock.listen(4)
    sock.settimeout(0.2)
    return sock


def read_exact(sock, length):
    data = bytearray()
    while len(data) < length:
        chunk = sock.recv(length - len(data))
        if not chunk:
            raise EOFError
        data.extend(chunk)
    return bytes(data)


class Server:
    def __init__(self, config):
        self.username = config["username"]
        self.password = config["password"]
        self.authorized = base64.b64decode(config["public"], validate=True)
        self.probes = {line.encode(): (line, b"") for line in config["probes"]}
        self.pending = None
        self.home = None
        self.key = host_key()
        self.lock = threading.Lock()
        self.attempts = 0
        self.methods = set()
        self.listener = listener()
        self.proxy = listener()
        self.proxy_user = config["proxy_user"].encode()
        self.proxy_password = config["proxy_password"].encode()
        self.tunnels = []
        self.stopped = threading.Event()
        self.workers = []
        self.thread = threading.Thread(target=self.accept)
        self.proxy_thread = threading.Thread(target=self.accept_proxy)
        self.thread.start()
        self.proxy_thread.start()

    def control(self, request):
        with self.lock:
            op = request["op"]
            if op == "permit":
                if self.pending is not None:
                    raise ValueError("上一条测试命令未执行")
                self.pending = (request["command"], base64.b64decode(request["input"], validate=True))
            elif op == "sftp":
                self.home = request["home"]
            elif op == "rotate":
                self.key = host_key()
            elif op not in ("ready", "stats"):
                raise ValueError("未知测试请求")
            return dict(op=op, port=self.listener.getsockname()[1], key=self.key.get_base64(),
                        proxy_port=self.proxy.getsockname()[1], tunnels=list(self.tunnels),
                        attempts=self.attempts, methods=sorted(self.methods))

    def accept_proxy(self):
        # 每次仅服务一个临时隧道，拒绝未认证客户端。目标固定为本进程的 SSH 监听端。
        while not self.stopped.is_set():
            try:
                client, _ = self.proxy.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with client:
                try:
                    client.settimeout(3)
                    self.tunnel(client)
                except (EOFError, OSError):
                    pass

    def tunnel(self, client):
        version, count = read_exact(client, 2)
        if version != 5 or 2 not in read_exact(client, count):
            client.sendall(b"\x05\xff")
            return
        client.sendall(b"\x05\x02")
        version, size = read_exact(client, 2)
        user = read_exact(client, size)
        password = read_exact(client, read_exact(client, 1)[0])
        if version != 1 or user != self.proxy_user or password != self.proxy_password:
            client.sendall(b"\x01\x01")
            return
        client.sendall(b"\x01\x00")
        version, command, reserved, kind = read_exact(client, 4)
        # localhost 可能先解析到 ::1。只校验字节，所有连接仍严格使用 127.0.0.1。
        if kind == 1 and read_exact(client, 4) == b"\x7f\0\0\x01":
            dns = "local"
        elif kind == 4 and read_exact(client, 16) == bytes(15) + b"\x01":
            dns = "local"
        elif kind == 3 and read_exact(client, read_exact(client, 1)[0]) == b"device.invalid":
            dns = "remote"
        else:
            return
        target = self.listener.getsockname()
        if (version, command, reserved) != (5, 1, 0) or read_exact(client, 2) != target[1].to_bytes(2, "big"):
            client.sendall(b"\x05\x02\0\x01" + bytes(6))
            return
        # 不对客户端提供的地址做 DNS 或 connect，只允许上述别名映射到已有回环端口。
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as ssh:
            ssh.settimeout(3)
            ssh.connect(target)
            with self.lock:
                self.tunnels.append(dns)
            client.sendall(b"\x05\0\0\x01\x7f\0\0\x01" + ssh.getsockname()[1].to_bytes(2, "big"))
            while not self.stopped.is_set():
                for source in select.select([client, ssh], [], [], 0.2)[0]:
                    chunk = source.recv(65536)
                    if not chunk:
                        return
                    (ssh if source is client else client).sendall(chunk)

    def take_permit(self, command, method):
        with self.lock:
            # 只在已签名认证后的 exec 中记录成功。除固定探测外，授权只允许消费一次。
            self.methods.add(method)
            if command in self.probes:
                return self.probes[command]
            if self.pending is None or command != self.pending[0].encode():
                return None
            permit, self.pending = self.pending, None
            return permit

    def accept(self):
        while not self.stopped.is_set():
            try:
                client, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            transport = paramiko.Transport(client)
            transport.add_server_key(self.key)
            transport.set_subsystem_handler('sftp', paramiko.SFTPServer, TestDirectories)
            worker = threading.Thread(target=self.serve, args=(transport,))
            self.workers.append((transport, worker))
            worker.start()

    def serve(self, transport):
        session = Session(self)
        try:
            transport.banner_timeout = 10
            transport.start_server(server=session)
            while transport.is_active() and not self.stopped.is_set():
                channel = transport.accept(0.2)
                if channel is None:
                    continue
                permit = session.requests[channel.get_id()].get(timeout=10)
                del session.requests[channel.get_id()]
                if permit is not None:
                    with channel:
                        execute(channel, permit)
        except (EOFError, OSError, paramiko.SSHException, queue.Empty):
            # 拒绝主机、错误口令与关闭会话都可能主动断开连接。
            pass
        finally:
            transport.close()

    def close(self):
        self.stopped.set()
        self.proxy.close()
        self.proxy_thread.join()
        self.listener.close()
        self.thread.join()
        for transport, worker in self.workers:
            transport.close()
            worker.join()


def main():
    home = Path(os.environ["KLADO_REMOTE_WORKSPACE_TEST_HOME"]).resolve(strict=True)
    if Path.cwd() != home / "browse" or not (home / "upstream.git/HEAD").is_file():
        raise RuntimeError("仅允许在本次回环测试临时目录中启动")
    server = Server(json.loads(sys.stdin.buffer.readline()))
    try:
        print(json.dumps(server.control({"op": "ready"})), flush=True)
        for line in sys.stdin.buffer:
            request = json.loads(line)
            if request["op"] == "stop":
                break
            print(json.dumps(server.control(request)), flush=True)
    finally:
        server.close()


if __name__ == "__main__":
    main()
