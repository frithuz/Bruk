"""Native RustFS in a temporary volume and an independent SigV4 download."""

from contextlib import contextmanager
import http.client
from pathlib import Path
import socket
import subprocess
import time
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[3]


class Bucket:
    def __init__(self, port, key):
        self.port = port
        self.key = key

    def request(self, method, path):
        args = ["/usr/bin/curl", "--disable", "--silent", "--show-error", "--fail",
                "--max-time", "10", "--aws-sigv4", "aws:amz:us-east-1:s3", "--config", "-",
                "--request", method, f"http://127.0.0.1:{self.port}/test-archive{path}"]
        user = f'user = "testarchive:{self.key}"\n'.encode()
        return subprocess.check_output(args, input=user, env={})

    def download(self):
        listing = ElementTree.fromstring(self.request("GET", "?list-type=2"))
        if listing.findtext("{*}IsTruncated") != "false":
            raise ValueError("Incomplete bucket listing")
        return {key.text: self.request("GET", "/" + key.text)
                for key in listing.findall(".//{*}Key")}

    def delayed(self, pause):
        # Forward the signed Host header unchanged. Hold the first write's
        # acknowledgement after RustFS accepts it, before object upload.
        def accept(method, path, headers, data):
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
            try:
                conn.request(method, path, data, headers=dict(headers))
                response = conn.getresponse()
                body = response.read()
                if method == "PUT" and response.status == 200:
                    pause()
                return response.status, body
            finally:
                conn.close()
        return accept


@contextmanager
def rustfs(folder, key, launcher):
    data = folder / "volume"
    data.mkdir()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    args = [ROOT / "node_modules/.bin/rustfs", "server", "--address", f"127.0.0.1:{port}",
            "--region", "us-east-1", data]
    env = dict(HOME=str(folder), PATH="/usr/bin:/bin", RUSTFS_CONSOLE_ENABLE="false",
               RUSTFS_ACCESS_KEY="testarchive", RUSTFS_SECRET_KEY=key)
    with launcher.owned_process(args, cwd=folder, env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
        deadline = time.monotonic() + 30
        while True:
            if child.poll() is not None or time.monotonic() > deadline:
                raise ValueError("RustFS failed to start. Check pnpm install and the native binary.")
            args = ["/usr/bin/curl", "-qfs", "--max-time", "1", f"http://127.0.0.1:{port}/health/ready"]
            if subprocess.run(args, env={}, stdout=subprocess.DEVNULL).returncode == 0:
                break
            time.sleep(0.1)
        bucket = Bucket(port, key)
        bucket.request("PUT", "")
        yield bucket
